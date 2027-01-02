use crate::contract::MediaError;
use crate::index::select_video_stream;
use crate::util::{container_base_us, stream_start_us};
use kerframe_core::export::ExportPixelFormat;
use rsmpeg::avformat::AVStreamRef;
use rsmpeg::avutil::{AVFrame, AVRational};
use rsmpeg::ffi;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) fn packet_is_keyframe(flags: i32) -> bool {
    i64::from(flags) & i64::from(ffi::AV_PKT_FLAG_KEY) != 0
}

pub(crate) fn is_hwaccel_descriptor(descriptor: &ffi::AVPixFmtDescriptor) -> bool {
    descriptor.flags & u64::from(ffi::AV_PIX_FMT_FLAG_HWACCEL) != 0
}

pub(crate) fn sane_time_base(time_base: AVRational) -> AVRational {
    if time_base.num <= 0 || time_base.den <= 0 {
        AVRational {
            num: 1,
            den: 1_000_000,
        }
    } else {
        time_base
    }
}

pub(crate) fn frame_raw_pts(frame: &AVFrame) -> i64 {
    if frame.best_effort_timestamp != ffi::AV_NOPTS_VALUE {
        frame.best_effort_timestamp
    } else {
        frame.pts
    }
}

pub(crate) fn corrupt_frame(frame: &AVFrame) -> bool {
    frame.flags & (ffi::AV_FRAME_FLAG_CORRUPT as i32) != 0 || frame.decode_error_flags != 0
}

pub(crate) fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), MediaError> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err(MediaError::Cancelled("video decode cancelled".to_owned()));
    }
    Ok(())
}

pub(crate) fn export_pixel_format(format: ExportPixelFormat) -> ffi::AVPixelFormat {
    match format {
        ExportPixelFormat::Nv12 => ffi::AV_PIX_FMT_NV12,
        ExportPixelFormat::P010le => ffi::AV_PIX_FMT_P010LE,
        ExportPixelFormat::Yuv420p => ffi::AV_PIX_FMT_YUV420P,
        ExportPixelFormat::Yuv420p10le => ffi::AV_PIX_FMT_YUV420P10LE,
        ExportPixelFormat::Yuv422p10le => ffi::AV_PIX_FMT_YUV422P10LE,
    }
}

pub(crate) fn video_stream<'a>(
    streams: &'a [AVStreamRef<'a>],
    requested: Option<u32>,
) -> Option<&'a AVStreamRef<'a>> {
    match requested {
        Some(index) => streams.iter().find(|stream| {
            u32::try_from(stream.index).ok() == Some(index)
                && stream.codecpar().codec_type == ffi::AVMEDIA_TYPE_VIDEO
        }),
        None => select_video_stream(streams),
    }
}

pub(crate) fn stream_base_us(format_start_time: i64, streams: &[AVStreamRef<'_>]) -> i64 {
    container_base_us(
        format_start_time,
        streams
            .iter()
            .map(|stream| stream_start_us(stream.start_time, sane_time_base(stream.time_base))),
    )
}
