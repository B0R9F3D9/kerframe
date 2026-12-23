#![expect(
    unsafe_code,
    reason = "FFmpeg logging callback ABI and bounded C string"
)]
use rsmpeg::ffi;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::Mutex;

unsafe extern "C" {
    fn kerframe_install_log_callback();
}

/// Install once during single-threaded startup before creating codecs.
pub fn install_ffmpeg_logging() {
    // SAFETY: the C callback and its Rust entry point live for the process lifetime.
    unsafe {
        kerframe_install_log_callback();
    }
    // SAFETY: startup precedes any concurrent FFmpeg calls.
    unsafe {
        ffi::av_log_set_level(
            if tracing::enabled!(target: "ffmpeg", tracing::Level::TRACE) {
                ffi::AV_LOG_DEBUG as i32
            } else if tracing::enabled!(target: "ffmpeg", tracing::Level::DEBUG) {
                ffi::AV_LOG_INFO as i32
            } else {
                ffi::AV_LOG_WARNING as i32
            },
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kerframe_log_line(context: *mut c_void, level: c_int, line: *const c_char) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: av_log accepts NULL or an object whose first field points to AVClass.
        let class = unsafe { context.cast::<*const ffi::AVClass>().as_ref() };
        // SAFETY: the class and its item_name callback remain valid during av_log.
        let class = class.and_then(|ptr| unsafe { ptr.as_ref() });
        let name = class.and_then(|class| {
            let item = class.item_name.map(|item_name| {
                // SAFETY: this is the same context that supplied the callback.
                unsafe { item_name(context) }
            });
            let ptr = item
                .filter(|ptr| !ptr.is_null())
                .unwrap_or(class.class_name);
            // SAFETY: both FFmpeg names are borrowed NUL-terminated strings.
            (!ptr.is_null()).then(|| unsafe { CStr::from_ptr(ptr) }.to_string_lossy())
        });
        let component = name.as_deref().unwrap_or("ffmpeg");
        // SAFETY: vsnprintf wrote a terminated stack buffer valid until this call returns.
        let line = unsafe { CStr::from_ptr(line) }.to_string_lossy();
        let message = line.trim();
        static LAST: Mutex<(i32, String, String)> = Mutex::new((0, String::new(), String::new()));
        if message.is_empty() {
            return;
        }
        if let Ok(mut last) = LAST.try_lock() {
            if last.0 == level && last.1 == message && last.2 == component {
                return;
            }
            last.0 = level;
            message.clone_into(&mut last.1);
            component.clone_into(&mut last.2);
        }
        match level {
            n if n <= ffi::AV_LOG_ERROR as i32 => {
                tracing::error!(target:"ffmpeg", component, "{message}")
            }
            n if n <= ffi::AV_LOG_WARNING as i32 => {
                tracing::warn!(target:"ffmpeg", component, "{message}")
            }
            n if n <= ffi::AV_LOG_INFO as i32 => {
                tracing::debug!(target:"ffmpeg", component, "{message}")
            }
            _ => tracing::trace!(target:"ffmpeg", component, "{message}"),
        }
    });
}
