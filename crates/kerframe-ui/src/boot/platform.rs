//! AppKit termination and preview color management.

#[cfg(target_os = "macos")]
pub(crate) use imp::{clear_shutdown, install_shutdown, quit_events, set_dirty, surface_ready};

pub fn configure_window_task(window: iced::window::Id) -> iced::Task<bool> {
    iced::window::run(window, |window| {
        #[cfg(target_os = "macos")]
        imp::ensure_quit_guard(window);
        configure_window_colorspace(window)
    })
}

pub fn configure_window_colorspace(window: &dyn iced::window::Window) -> bool {
    #[cfg(target_os = "macos")]
    return imp::with_view(window, imp::configure_srgb);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        true
    }
}

#[cfg(target_os = "macos")]
mod imp {
    #![expect(
        unsafe_code,
        reason = "AppKit window handle and Objective-C delegate method ABI"
    )]

    use std::cell::RefCell;
    use std::panic::AssertUnwindSafe;
    use std::sync::Arc;
    use tokio::sync::Notify;

    use objc2::rc::{Weak, autoreleasepool};
    use objc2::runtime::{AnyObject, Imp, Sel};
    use objc2::{MainThreadMarker, sel};
    use objc2_app_kit::{NSApplication, NSApplicationTerminateReply as Reply, NSView, NSWindow};
    use objc2_core_graphics::{CGColorSpace, kCGColorSpaceSRGB};
    use objc2_quartz_core::{CALayer, CAMetalLayer};
    use wgpu::rwh::{HasWindowHandle, RawWindowHandle};

    thread_local! {
        static EDITOR: RefCell<Option<Weak<NSWindow>>> = const { RefCell::new(None) };
    }

    pub(crate) fn surface_ready(window: &dyn HasWindowHandle) {
        ensure_quit_guard(window);
        if with_view(window, configure_srgb) {
            tracing::debug!("Configured sRGB on editor Metal layer");
        }
    }

    pub(crate) fn ensure_quit_guard(window: &dyn HasWindowHandle) {
        with_view(window, |view| {
            install_quit_guard(view);
            true
        });
    }

    pub(crate) fn with_view(
        window: &dyn HasWindowHandle,
        action: impl FnOnce(&NSView) -> bool,
    ) -> bool {
        let Some(_main) = MainThreadMarker::new() else {
            tracing::warn!("AppKit setup requires the main thread");
            return false;
        };
        let Ok(handle) = window.window_handle() else {
            tracing::warn!("Window handle unavailable during AppKit setup");
            return false;
        };
        let RawWindowHandle::AppKit(raw) = handle.as_raw() else {
            tracing::warn!("Expected an AppKit window handle");
            return false;
        };
        // SAFETY: The borrowed AppKit handle keeps the NSView live on the main thread.
        let view = unsafe { raw.ns_view.cast::<NSView>().as_ref() };
        objc2::exception::catch(AssertUnwindSafe(|| autoreleasepool(|_| action(view))))
            .unwrap_or_else(|_| {
                tracing::warn!("Objective-C exception during AppKit setup");
                false
            })
    }

    fn install_quit_guard(view: &NSView) {
        use objc2::MainThreadOnly;
        let Some(window) = view.window() else {
            tracing::warn!("Editor view has no window for termination handling");
            return;
        };
        EDITOR.with_borrow_mut(|slot| {
            if slot.as_ref().and_then(Weak::load).is_none() {
                *slot = Some(Weak::new(&window));
            }
        });
        let app = NSApplication::sharedApplication(view.mtm());
        let Some(delegate) = app.delegate() else {
            tracing::warn!("Missing application delegate");
            return;
        };
        let object: &AnyObject = (*delegate).as_ref();
        let class = object.class();
        let selector = sel!(applicationShouldTerminate:);
        if class.name() != c"WinitApplicationDelegate" {
            tracing::warn!(delegate = ?class.name(), "Unexpected AppKit delegate, quit guard unavailable");
            return;
        }
        // SAFETY: The Objective-C runtime erases IMP signatures. On 64-bit macOS
        // NSUInteger is Q, followed by self, _cmd and the NSApplication argument.
        let imp = unsafe {
            std::mem::transmute::<
                extern "C-unwind" fn(&AnyObject, Sel, Option<&NSApplication>) -> Reply,
                Imp,
            >(should_terminate)
        };
        if let Some(method) = class.instance_method(selector) {
            if !std::ptr::fn_addr_eq(method.implementation(), imp) {
                tracing::warn!("Application delegate already handles termination");
            }
            return;
        }
        // SAFETY: The registered class lives for the process. Adding a method preserves
        // winit's delegate identity and never replaces an existing implementation.
        if unsafe {
            objc2::ffi::class_addMethod(
                std::ptr::from_ref(class).cast_mut(),
                selector,
                imp,
                c"Q@:@".as_ptr(),
            )
        }
        .as_bool()
        {
            // AppKit caches optional delegate selectors when assigning the delegate.
            app.setDelegate(None);
            app.setDelegate(Some(&delegate));
            tracing::debug!("Installed AppKit termination guard");
        } else {
            tracing::warn!("Could not install AppKit termination guard");
        }
    }

    thread_local! {
        static DIRTY: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
        static SHUTDOWN: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
        static QUIT: RefCell<Arc<Notify>> = RefCell::new(Arc::new(Notify::new()));
    }

    pub(crate) fn quit_events() -> impl iced::futures::Stream<Item = ()> {
        let quit = QUIT.with_borrow(Arc::clone);
        iced::futures::stream::unfold(quit, |quit| async move {
            quit.notified().await;
            Some(((), quit))
        })
    }

    pub(crate) fn set_dirty(dirty: bool) {
        DIRTY.set(dirty);
    }

    pub(crate) fn install_shutdown(shutdown: impl FnOnce() + 'static) {
        SHUTDOWN.set(Some(Box::new(shutdown)));
    }

    pub(crate) fn clear_shutdown() {
        SHUTDOWN.set(None);
        QUIT.set(Arc::new(Notify::new()));
        EDITOR.set(None);
        DIRTY.set(true);
    }

    extern "C-unwind" fn should_terminate(
        _: &AnyObject,
        _: Sel,
        app: Option<&NSApplication>,
    ) -> Reply {
        std::panic::catch_unwind(AssertUnwindSafe(|| {
            objc2::exception::catch(AssertUnwindSafe(|| {
                autoreleasepool(|_| {
                    let Some(main) = MainThreadMarker::new() else {
                        return Reply::TerminateCancel;
                    };
                    let shared;
                    let app = match app {
                        Some(app) => app,
                        None => {
                            shared = NSApplication::sharedApplication(main);
                            &shared
                        }
                    };
                    request_quit(app)
                })
            }))
            .unwrap_or_else(|_| {
                tracing::warn!("AppKit exception during termination");
                Reply::TerminateCancel
            })
        }))
        .unwrap_or(Reply::TerminateCancel)
    }

    fn request_quit(app: &NSApplication) -> Reply {
        use objc2::runtime::NSObjectProtocol;
        let window = EDITOR.with_borrow(|slot| slot.as_ref().and_then(Weak::load));
        let blocked = app.modalWindow().is_some()
            || window.as_ref().is_some_and(|w| w.attachedSheet().is_some())
            || app
                .windows()
                .iter()
                .any(|w| w.isVisible() && w.isKindOfClass(objc2::class!(NSSavePanel)));
        if blocked {
            activate_app(app);
        }
        route_quit(blocked, || {
            QUIT.with_borrow(|quit| quit.notify_one());
            reveal_editor(app, window.as_deref());
        })
    }

    fn route_quit(blocked: bool, prompt: impl FnOnce()) -> Reply {
        if blocked {
            return Reply::TerminateCancel;
        }
        if !DIRTY.get() {
            // AppKit can exit without returning from the iced event loop.
            if let Some(finish) = SHUTDOWN.take() {
                finish();
                return Reply::TerminateNow;
            }
            QUIT.with_borrow(|quit| quit.notify_one());
            return Reply::TerminateCancel;
        }
        prompt();
        Reply::TerminateCancel
    }

    fn activate_app(app: &NSApplication) {
        use objc2::runtime::NSObjectProtocol;
        app.unhide(None);
        if app.respondsToSelector(sel!(activate)) {
            app.activate();
        } else {
            #[expect(deprecated, reason = "macOS before 14 lacks activate")]
            app.activateIgnoringOtherApps(true);
        }
    }

    fn reveal_editor(app: &NSApplication, window: Option<&NSWindow>) {
        activate_app(app);
        if let Some(window) = window {
            if window.isMiniaturized() {
                window.deminiaturize(None);
            }
            window.makeKeyAndOrderFront(None);
        }
    }

    pub(crate) fn configure_srgb(view: &NSView) -> bool {
        let Some(layer) = view.layer() else {
            tracing::warn!("Editor view has no backing layer");
            return false;
        };
        // SAFETY: CoreGraphics exports the immutable sRGB name for the process lifetime.
        let Some(space) = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })) else {
            tracing::warn!("CoreGraphics could not create sRGB");
            return false;
        };
        if apply_srgb(&layer, &space, 8) {
            true
        } else {
            tracing::warn!("No Metal layer found in editor view");
            false
        }
    }

    fn apply_srgb(layer: &CALayer, space: &CGColorSpace, remaining: u8) -> bool {
        let mut applied = false;
        if let Some(metal) = layer.downcast_ref::<CAMetalLayer>() {
            metal.setColorspace(Some(space));
            applied = true;
        }
        if remaining == 0 {
            return applied;
        }
        // SAFETY: View layers are confined to the main thread. Detached test trees
        // are owned exclusively by the calling thread during traversal.
        let Some(children) = (unsafe { layer.sublayers() }) else {
            return applied;
        };
        for child in children.iter() {
            applied |= apply_srgb(&child, space, remaining - 1);
        }
        applied
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn native_quit_respects_panels_and_finishes_only_clean_sessions() {
            use std::cell::Cell;
            use std::rc::Rc;
            let finished = Rc::new(Cell::new(false));
            let flag = Rc::clone(&finished);
            install_shutdown(move || {
                assert!(SHUTDOWN.take().is_none());
                flag.set(true);
            });
            let prompted = Cell::new(false);
            let prompt = || prompted.set(true);
            for dirty in [false, true] {
                set_dirty(dirty);
                assert_eq!(route_quit(true, prompt), Reply::TerminateCancel);
                assert!(!prompted.get() && !finished.get());
            }
            assert_eq!(route_quit(false, prompt), Reply::TerminateCancel);
            assert!(prompted.replace(false) && !finished.get());
            set_dirty(false);
            assert_eq!(route_quit(false, prompt), Reply::TerminateNow);
            assert!(!prompted.get() && finished.get());
            clear_shutdown();
        }

        #[test]
        fn pending_quit_does_not_cross_sessions() {
            use iced::futures::{FutureExt, StreamExt};
            QUIT.with_borrow(|quit| quit.notify_one());
            clear_shutdown();
            let mut events = std::pin::pin!(quit_events());
            assert!(events.next().now_or_never().is_none());
            QUIT.with_borrow(|quit| quit.notify_one());
            assert_eq!(events.next().now_or_never(), Some(Some(())));
        }

        #[test]
        fn srgb_reaches_nested_metal_layers_only() -> Result<(), &'static str> {
            // SAFETY: CoreGraphics exports the immutable name for the process lifetime.
            let name = unsafe { kCGColorSpaceSRGB };
            let space = CGColorSpace::with_name(Some(name)).ok_or("sRGB unavailable")?;
            let root = CALayer::new();
            let child = CALayer::new();
            root.addSublayer(&child);
            assert!(!apply_srgb(&root, &space, 8));
            let first = CAMetalLayer::new();
            let second = CAMetalLayer::new();
            child.addSublayer(&first);
            first.addSublayer(&second);
            assert!(!apply_srgb(&root, &space, 0));
            assert!(apply_srgb(&root, &space, 8));
            for layer in [first, second] {
                let actual = layer.colorspace().ok_or("missing Metal colorspace")?;
                assert_eq!(CGColorSpace::name(Some(&actual)).as_deref(), Some(name));
            }
            Ok(())
        }
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "reveals a file in the platform file manager"
)]
pub(crate) fn reveal(path: &std::path::Path) -> std::io::Result<()> {
    use std::process::Command;
    #[cfg(target_os = "macos")]
    let status = Command::new("open").arg("-R").arg(path).status()?;
    #[cfg(windows)]
    let status = {
        let mut arg = std::ffi::OsString::from("/select,");
        arg.push(path.as_os_str());
        Command::new("explorer").arg(arg).status()?
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let status = {
        use std::os::unix::ffi::OsStrExt;
        let mut uri = String::from("file://");
        for &b in path.as_os_str().as_bytes() {
            if b.is_ascii_alphanumeric() || b == b'/' {
                uri.push(char::from(b));
            } else {
                use std::fmt::Write;
                let _ = write!(uri, "%{b:02X}");
            }
        }
        if Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.FileManager1",
                "--object-path",
                "/org/freedesktop/FileManager1",
                "--method",
                "org.freedesktop.FileManager1.ShowItems",
                &format!("['{uri}']"),
                "",
            ])
            .status()
            .is_ok_and(|s| s.success())
        {
            return Ok(());
        }
        Command::new("xdg-open")
            .arg(path.parent().unwrap_or(path))
            .status()?
    };
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("Could not reveal file"))
    }
}
