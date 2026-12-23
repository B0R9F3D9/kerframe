//! Native editor menu and preview color space on macOS.

use iced::window::Window;

/// Schedules the sRGB layer configuration through Iced's window handle hook.
pub fn configure_window_task(window: iced::window::Id) -> iced::Task<bool> {
    iced::window::run(window, |window| configure_window_colorspace(window))
}

#[cfg(target_os = "macos")]
pub fn configure_window_colorspace(window: &dyn Window) -> bool {
    imp::configure(window)
}

#[cfg(not(target_os = "macos"))]
pub fn configure_window_colorspace(_window: &dyn Window) -> bool {
    true
}

#[cfg(target_os = "macos")]
mod imp {
    #![expect(
        unsafe_code,
        unexpected_cfgs,
        reason = "macOS AppKit and CAMetalLayer Objective-C interop and objc macro cfgs"
    )]

    use iced::window::Window;

    const MAX_LAYER_DEPTH: u8 = 8;

    // The single editor window owns the unsaved-project prompt. AppKit's
    // terminate: bypasses windowShouldClose: and the iced close subscription.
    fn route_quit_to_window() {
        use objc::runtime::Object;
        use objc::{class, msg_send, sel, sel_impl};

        // SAFETY: Called on the AppKit main thread during window setup. The
        // application owns the menu hierarchy throughout these synchronous calls.
        unsafe {
            let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
            let bar: *mut Object = msg_send![app, mainMenu];
            let count: isize = msg_send![bar, numberOfItems];
            if count == 0 {
                return;
            }
            let root: *mut Object = msg_send![bar, itemAtIndex: 0_isize];
            let menu: *mut Object = msg_send![root, submenu];
            if menu.is_null() {
                return;
            }
            let target = std::ptr::null_mut::<Object>();
            let index: isize =
                msg_send![menu, indexOfItemWithTarget: target andAction: sel!(terminate:)];
            if index >= 0 {
                let quit: *mut Object = msg_send![menu, itemAtIndex: index];
                let _: () = msg_send![quit, setAction: sel!(performClose:)];
            }
        }
    }

    pub(super) fn configure(window: &dyn Window) -> bool {
        use iced::window::raw_window_handle::RawWindowHandle;

        let Ok(handle) = window.window_handle() else {
            return false;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return false;
        };
        use objc::runtime::{Object, YES};
        use objc::{msg_send, sel, sel_impl};

        route_quit_to_window();
        let ns_view = appkit.ns_view.as_ptr().cast::<Object>();
        // SAFETY: `ns_view` comes from a valid AppKit window handle supplied by Iced,
        // and the message runs on the UI thread.
        let _: () = unsafe { msg_send![ns_view, setWantsLayer: YES] };
        // SAFETY: `ns_view` is a live AppKit view on the UI thread; `layer` is its optional backing layer.
        let layer: *mut Object = unsafe { msg_send![ns_view, layer] };
        if layer.is_null() {
            return false;
        }
        // SAFETY: CoreGraphics returns a +1 retained sRGB color-space reference or null.
        let space = unsafe { cg::create_srgb() };
        if space.is_null() {
            return false;
        }
        // SAFETY: `layer` and `space` are live on the UI thread for the duration of the call.
        let applied = unsafe { apply_colorspace(layer, space, 0) };
        // SAFETY: `space` was created by `cg::create_srgb` and has not been released yet.
        unsafe { cg::release(space) };
        applied
    }

    unsafe fn apply_colorspace(
        layer: *mut objc::runtime::Object,
        space: *mut std::ffi::c_void,
        depth: u8,
    ) -> bool {
        use objc::runtime::{BOOL, Object, YES};
        use objc::{msg_send, sel, sel_impl};

        if layer.is_null() || depth > MAX_LAYER_DEPTH {
            return false;
        }
        let mut applied = false;
        // SAFETY: `layer` is a live Objective-C object from an AppKit view hierarchy on the UI thread.
        let responds: BOOL = unsafe { msg_send![layer, respondsToSelector: sel!(setColorspace:)] };
        if responds == YES {
            // SAFETY: `respondsToSelector:` confirmed this is a CAMetalLayer-compatible object;
            // `space` is a live CGColorSpaceRef retained by the property until `cg::release`.
            let _: () = unsafe { msg_send![layer, setColorspace: space] };
            applied = true;
        }
        // SAFETY: querying `sublayers` is valid for any CALayer instance.
        let sublayers: *mut Object = unsafe { msg_send![layer, sublayers] };
        if !sublayers.is_null() {
            // SAFETY: `sublayers` is nil or an NSArray of CALayer objects.
            let count: usize = unsafe { msg_send![sublayers, count] };
            for index in 0..count {
                // SAFETY: `index` is within `[0, count)` reported by the same NSArray.
                let sublayer: *mut Object = unsafe { msg_send![sublayers, objectAtIndex: index] };
                // SAFETY: `sublayer` is a valid element of the NSArray owned by the layer on the UI thread.
                if unsafe { apply_colorspace(sublayer, space, depth.saturating_add(1)) } {
                    applied = true;
                }
            }
        }
        applied
    }

    mod cg {
        use std::ffi::c_void;

        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            static kCGColorSpaceSRGB: *const c_void;
            fn CGColorSpaceCreateWithName(name: *const c_void) -> *mut c_void;
            fn CGColorSpaceRelease(space: *mut c_void);
        }

        pub(super) unsafe fn create_srgb() -> *mut c_void {
            // SAFETY: CoreGraphics exports the immutable `kCGColorSpaceSRGB` CFString
            // symbol and returns a +1 retained color-space reference.
            unsafe { CGColorSpaceCreateWithName(kCGColorSpaceSRGB) }
        }

        pub(super) unsafe fn release(space: *mut c_void) {
            if !space.is_null() {
                // SAFETY: `space` is an owned CGColorSpaceRef returned by `create_srgb`.
                unsafe { CGColorSpaceRelease(space) };
            }
        }
    }
}
