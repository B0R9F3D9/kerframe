use super::moov_expected_total_frames;
use super::moov_reserve_bytes;
use super::mux_header_outcome;
use super::mux_options_for_muxer;
use super::open_output_mux;
use super::open_output_mux_with_options;
use super::write_mux_header_options;
use crate::MediaError;
use crate::paths::media_file_url;
use crate::probe::encoders::detect_software_encoders;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use kerframe_core::Rational;
use kerframe_core::export::{AudioCodec, EncoderKind, ExportPixelFormat};
use rsmpeg::avcodec::{AVCodec, AVCodecContext};
use rsmpeg::avutil::{AVDictionary, AVRational};

use super::{AudioEncodeSpec, EncodeInputFrame, MediaEncoder, VideoEncodeSpec, encoding_error};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
static TRACING_TEST_LOCK: Mutex<()> = Mutex::new(());

// Scoped dispatchers share the global callsite interest cache; serialize tests
// that trigger the same warning callsite while one subscriber is installed.
fn lock_tracing_tests() -> std::sync::MutexGuard<'static, ()> {
    TRACING_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone)]
struct SharedBuffer(Arc<Mutex<Vec<u8>>>);

impl SharedBuffer {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Vec::new())))
    }

    fn matches(&self, needle: &str) -> Result<bool, std::io::Error> {
        Ok(self.contents()?.contains(needle))
    }

    fn contents(&self) -> Result<String, std::io::Error> {
        let bytes = self
            .0
            .lock()
            .map_err(|_| std::io::Error::other("log buffer lock poisoned"))?
            .clone();
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

impl std::io::Write for SharedBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| std::io::Error::other("log buffer lock poisoned"))?
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for SharedBuffer {
    type Writer = SharedBuffer;

    fn make_writer(&'a self) -> Self::Writer {
        Self(Arc::clone(&self.0))
    }
}

fn capture_warnings() -> (SharedBuffer, tracing::subscriber::DefaultGuard) {
    let buffer = SharedBuffer::new();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buffer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();
    (buffer, guard)
}

fn unique_path(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{}-{seq}-{name}", std::process::id()))
}

fn software_h264() -> Option<String> {
    let detected = detect_software_encoders();
    for preferred in ["libx264", "libopenh264"] {
        if detected
            .iter()
            .any(|info| info.available && info.id == preferred)
        {
            return Some(preferred.to_owned());
        }
    }
    detected
        .into_iter()
        .find(|info| info.available && info.codec == "h264" && info.kind == EncoderKind::Software)
        .map(|info| info.id)
}

fn video_spec(
    encoder: &str,
    pixel_format: ExportPixelFormat,
    width: u32,
    height: u32,
) -> VideoEncodeSpec {
    VideoEncodeSpec {
        encoder: encoder.to_owned(),
        width,
        height,
        fps: Rational::new(30, 1),
        pixel_format,
        export_alpha: false,
        expected_frames: 2,
        user_options: BTreeMap::new(),
        internal_options: BTreeMap::new(),
    }
}

fn video_bytes(format: ExportPixelFormat, width: u32, height: u32) -> usize {
    let pixels = width as usize * height as usize;
    match format {
        ExportPixelFormat::Nv12 | ExportPixelFormat::Yuv420p => pixels * 3 / 2,
        ExportPixelFormat::Yuv422p10le => pixels * 4,
        ExportPixelFormat::P010le | ExportPixelFormat::Yuv420p10le => pixels * 3,
    }
}

fn encode_two_frames(path: &std::path::Path, spec: &VideoEncodeSpec) -> Result<(), MediaError> {
    let mut encoder = MediaEncoder::create(path, spec, None)?;
    let mut input = EncodeInputFrame::new(spec)?;
    let zeros = vec![0_u8; video_bytes(spec.pixel_format, spec.width, spec.height)];
    for _ in 0..2 {
        input.copy_from(&zeros)?;
        encoder.write_prepared_video(&mut input)?;
    }
    encoder.finish()
}

#[test]
fn encodes_all_native_pixel_formats() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    for format in [
        ExportPixelFormat::Yuv420p,
        ExportPixelFormat::Nv12,
        ExportPixelFormat::Yuv420p10le,
        ExportPixelFormat::P010le,
        ExportPixelFormat::Yuv422p10le,
    ] {
        let spec = video_spec("rawvideo", format, 64, 64);
        let path = unique_path(dir.path(), &format!("{format:?}.nut"));
        encode_two_frames(&path, &spec)
            .map_err(|error| std::io::Error::other(format!("rawvideo/{format:?}: {error}")))?;
        assert!(path.exists());
        assert!(std::fs::metadata(&path)?.len() > 0);
    }
    Ok(())
}

#[test]
fn svt_rejects_bitrate_caps_and_cleans_up_failed_codec_open()
-> Result<(), Box<dyn std::error::Error>> {
    if !MediaEncoder::is_encoder_linked(c"libsvtav1") {
        return Ok(());
    }

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("invalid.mp4");
    let mut spec = video_spec("libsvtav1", ExportPixelFormat::Yuv420p, 64, 64);
    for params in ["rc=1:mbr=4000", "mbr=4000:rc=2:pred-struct=1"] {
        spec.user_options
            .insert("svtav1-params".into(), params.into());
        assert!(matches!(
            MediaEncoder::create(&path, &spec, None),
            Err(MediaError::InvalidData(_))
        ));
    }

    spec.user_options.clear();
    spec.user_options.insert("preset".into(), "invalid".into());
    assert!(matches!(
        MediaEncoder::create(&path, &spec, None),
        Err(MediaError::Ffmpeg(_))
    ));
    assert!(dir.path().read_dir()?.next().is_none());
    Ok(())
}

#[test]
fn libsvtav1_encodes_10bit_frames() -> Result<(), Box<dyn std::error::Error>> {
    let available = detect_software_encoders()
        .into_iter()
        .any(|info| info.available && info.id == "libsvtav1");
    if !available {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let mut spec = video_spec("libsvtav1", ExportPixelFormat::Yuv420p10le, 64, 64);
    spec.user_options
        .insert("preset".to_owned(), "8".to_owned());
    let path = unique_path(dir.path(), "svtav1-10bit.mp4");
    encode_two_frames(&path, &spec).map_err(std::io::Error::other)?;
    assert!(path.exists());
    assert!(std::fs::metadata(&path)?.len() > 0);
    Ok(())
}

#[test]
fn profile_and_level_options_are_consumed_by_linked_encoders()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    for (id, name, profile, level, extension) in [
        ("libopenh264", c"libopenh264", "main", Some("4.1"), "mp4"),
        ("libsvtav1", c"libsvtav1", "main", Some("5.1"), "mp4"),
        ("prores_ks", c"prores_ks", "hq", None, "mov"),
        ("dnxhd", c"dnxhd", "dnxhr_hq", None, "mov"),
        ("libvpx-vp9", c"libvpx-vp9", "0", None, "webm"),
    ] {
        if !MediaEncoder::is_encoder_linked(name) {
            continue;
        }
        let mut spec = video_spec(id, ExportPixelFormat::Yuv420p, 256, 256);
        spec.internal_options
            .insert("profile".to_owned(), profile.to_owned());
        if let Some(level) = level {
            spec.internal_options
                .insert("level".to_owned(), level.to_owned());
        }
        if id == "libsvtav1" {
            spec.user_options
                .insert("preset".to_owned(), "8".to_owned());
        }
        if id == "dnxhd" {
            spec.internal_options
                .insert("b".to_owned(), "20000k".to_owned());
        }
        let path = unique_path(dir.path(), &format!("profile-{id}.{extension}"));
        let mut encoder = MediaEncoder::create(&path, &spec, None)
            .map_err(|error| std::io::Error::other(format!("{id} open: {error}")))?;
        let mut input = EncodeInputFrame::new(&spec)?;
        let bytes = if matches!(id, "prores_ks" | "dnxhd") {
            vec![0_u8; spec.width as usize * spec.height as usize * 4]
        } else {
            vec![0_u8; video_bytes(spec.pixel_format, spec.width, spec.height)]
        };
        for _ in 0..2 {
            input.copy_from(&bytes)?;
            encoder.write_prepared_video(&mut input)?;
        }
        encoder
            .finish()
            .map_err(|error| std::io::Error::other(format!("{id} finish: {error}")))?;
        assert!(path.exists(), "{id}");
    }
    Ok(())
}

#[test]
fn short_final_audio_block_works_for_aac_and_opus() -> Result<(), Box<dyn std::error::Error>> {
    let Some(encoder_id) = software_h264() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    for (codec, extension, codec_name) in [
        (AudioCodec::Aac, "mp4", c"aac"),
        (AudioCodec::Opus, "mkv", c"libopus"),
    ] {
        if AVCodec::find_encoder_by_name(codec_name).is_none() {
            continue;
        }
        let spec = video_spec(&encoder_id, ExportPixelFormat::Yuv420p, 64, 64);
        let audio = AudioEncodeSpec {
            codec,
            bitrate_kbps: 96,
            sample_rate: 48_000,
            channels: 2,
            expected_frames: 2_000,
        };
        let path = unique_path(dir.path(), &format!("short-{extension}.{extension}"));
        let mut encoder = MediaEncoder::create(&path, &spec, Some(audio))?;
        let mut input = EncodeInputFrame::new(&spec)?;
        let zeros = vec![0_u8; video_bytes(spec.pixel_format, 64, 64)];
        input.copy_from(&zeros)?;
        encoder.write_prepared_video(&mut input)?;
        let block = encoder.audio_block_frames().ok_or("missing audio block")?;
        encoder.write_audio(&vec![0.0; block * 2])?;
        encoder.write_audio(&vec![0.0; 123 * 2])?;
        assert!(encoder.write_audio(&vec![0.0; block * 2]).is_err());
        input.copy_from(&zeros)?;
        encoder.write_prepared_video(&mut input)?;
        encoder.finish()?;
        assert!(path.exists());
        assert!(std::fs::metadata(&path)?.len() > 0);
    }
    Ok(())
}

#[test]
fn unknown_option_warns_and_drop_cleanup_are_safe() -> Result<(), Box<dyn std::error::Error>> {
    let _trace_guard = lock_tracing_tests();
    let Some(encoder_id) = software_h264() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let mut spec = video_spec(&encoder_id, ExportPixelFormat::Yuv420p, 64, 64);
    spec.user_options
        .insert("definitely_not_an_option".to_owned(), "1".to_owned());
    let path = dir.path().join("unknown.mp4");
    let (logs, guard) = capture_warnings();
    let encoder = MediaEncoder::create(&path, &spec, None)?;
    drop(encoder);
    drop(guard);
    assert!(!path.exists());
    assert!(
        logs.matches("definitely_not_an_option")?,
        "unrecognized option must be logged: {}",
        logs.contents()?
    );
    assert!(
        logs.matches("WARN")?,
        "unrecognized option must be logged at WARN: {}",
        logs.contents()?
    );

    let path = dir.path().join("drop.mp4");
    std::fs::write(&path, b"existing")?;
    let drop_spec = video_spec(&encoder_id, ExportPixelFormat::Yuv420p, 64, 64);
    let encoder = MediaEncoder::create(&path, &drop_spec, None)?;
    drop(encoder);
    assert_eq!(std::fs::read(&path)?, b"existing");
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            name.to_str()
                .is_some_and(|name| name.starts_with(".kerframe-export-"))
                .then(|| entry.path())
        })
        .collect();
    assert!(leftovers.is_empty(), "leftover temp paths: {leftovers:?}");
    Ok(())
}

#[test]
fn unrecognized_internal_video_option_fails() -> Result<(), Box<dyn std::error::Error>> {
    let _trace_guard = lock_tracing_tests();
    let Some(encoder_id) = software_h264() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let mut spec = video_spec(&encoder_id, ExportPixelFormat::Yuv420p, 64, 64);
    spec.internal_options.insert(
        "definitely_not_an_internal_option".to_owned(),
        "1".to_owned(),
    );
    let path = dir.path().join("internal-video.mp4");
    let error = MediaEncoder::create(&path, &spec, None)
        .err()
        .ok_or("unrecognized internal video option must fail")?;
    assert!(
        error
            .to_string()
            .contains("unrecognized internal video encoder options"),
        "{error}"
    );
    assert!(
        error
            .to_string()
            .contains("definitely_not_an_internal_option")
    );
    assert!(!path.exists());
    Ok(())
}

#[test]
fn unrecognized_internal_mux_and_io_options_fail() -> Result<(), Box<dyn std::error::Error>> {
    let _trace_guard = lock_tracing_tests();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("mux-options.mp4");
    let url = media_file_url(&path)?;

    let io_error = open_output_mux_with_options(
        &url,
        Some(AVDictionary::new(
            c"kerframe_not_a_protocol_option",
            c"1",
            0,
        )),
    )
    .err()
    .ok_or("unrecognized internal output protocol option must fail")?;
    assert!(
        io_error
            .to_string()
            .contains("unrecognized internal output protocol options"),
        "{io_error}"
    );

    let mut mux = open_output_mux(&url)?;
    let requires_headers =
        (i64::from(mux.oformat().flags) & i64::from(rsmpeg::ffi::AVFMT_GLOBALHEADER)) != 0;
    let codec = AVCodec::find_encoder_by_name(c"mpeg4").ok_or("mpeg4 encoder missing")?;
    let mut context = AVCodecContext::new(&codec);
    context.set_width(64);
    context.set_height(64);
    context.set_time_base(AVRational { num: 1, den: 30 });
    context.set_framerate(AVRational { num: 30, den: 1 });
    context.set_pix_fmt(rsmpeg::ffi::AV_PIX_FMT_YUV420P);
    if requires_headers {
        context.set_flags(context.flags | (rsmpeg::ffi::AV_CODEC_FLAG_GLOBAL_HEADER as i32));
    }
    context
        .open(None)
        .map_err(|error| encoding_error("open test video codec", error))?;
    {
        let mut stream = mux.new_stream();
        stream.set_time_base(context.time_base);
        stream.set_avg_frame_rate(AVRational { num: 30, den: 1 });
        stream.codecpar_mut().from_context(&context);
    }
    let leftovers = write_mux_header_options(
        &mut mux,
        Some(AVDictionary::new(c"kerframe_not_a_muxer_option", c"1", 0)),
    )?;
    assert_eq!(leftovers, vec!["kerframe_not_a_muxer_option".to_owned()]);
    let mux_error = mux_header_outcome(&leftovers, true)
        .err()
        .ok_or("unrecognized internal muxer option must fail")?;
    assert!(
        mux_error
            .to_string()
            .contains("unrecognized internal container muxer options"),
        "{mux_error}"
    );
    Ok(())
}

#[test]
fn moov_reserve_uses_64k_floor_and_faststart_for_unknown_or_huge_length()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(moov_expected_total_frames(100, Some(0), 0), 0);
    assert_eq!(moov_expected_total_frames(0, Some(100), 1), 0);
    assert_eq!(moov_expected_total_frames(100, Some(1000), 1), 101);
    assert_eq!(moov_expected_total_frames(100, None, 0), 100);
    assert_eq!(moov_reserve_bytes(0), None);
    assert_eq!(moov_reserve_bytes(2), Some(64 * 1024));
    assert_eq!(moov_reserve_bytes(100_000), Some(6_400_000));
    let over_limit = u64::try_from(i32::MAX / 64).unwrap_or(u64::MAX) + 2;
    assert_eq!(moov_reserve_bytes(over_limit), None);
    assert_eq!(moov_reserve_bytes(u64::MAX), None);

    let (faststart_options, reserve) = mux_options_for_muxer(true, 0, false)?;
    assert!(!reserve);
    let faststart_options = faststart_options.ok_or("missing faststart options")?;
    assert!(
        faststart_options
            .get(c"movflags", None, 0)
            .is_some_and(|entry| entry.value().to_bytes() == b"+faststart")
    );
    assert!(faststart_options.get(c"moov_size", None, 0).is_none());

    let (reserve_options, reserve) = mux_options_for_muxer(true, 2, false)?;
    assert!(reserve);
    let reserve_options = reserve_options.ok_or("missing reserve options")?;
    assert!(
        reserve_options
            .get(c"moov_size", None, 0)
            .is_some_and(|entry| entry.value().to_bytes() == b"65536")
    );
    assert!(reserve_options.get(c"movflags", None, 0).is_none());

    let (overflow_options, reserve) = mux_options_for_muxer(true, u64::MAX, false)?;
    assert!(!reserve);
    let overflow_options = overflow_options.ok_or("missing overflow options")?;
    assert!(overflow_options.get(c"movflags", None, 0).is_some());
    Ok(())
}

#[test]
fn write_prepared_video_rejects_pending_deferred_packets() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempfile::tempdir()?;
    let spec = video_spec("rawvideo", ExportPixelFormat::Yuv420p, 64, 64);
    let path = unique_path(dir.path(), "deferred.nut");
    let mut encoder = MediaEncoder::create(&path, &spec, None)?;
    encoder.defer_video_packets();
    let mut input = EncodeInputFrame::new(&spec)?;
    let zeros = vec![0_u8; video_bytes(spec.pixel_format, 64, 64)];
    input.copy_from(&zeros)?;
    encoder.write_prepared_video(&mut input)?;
    encoder.begin_muxing_audio()?;
    let error = encoder
        .write_prepared_video(&mut input)
        .expect_err("pending deferred packets must block new video");
    assert!(
        error.to_string().contains("deferred packets are pending"),
        "{error}"
    );
    encoder.finish_deferred_video()?;
    encoder.finish()?;
    Ok(())
}
