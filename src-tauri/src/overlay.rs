#[cfg(windows)]
use windows::Win32::Foundation::COLORREF;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos,
    GWL_EXSTYLE, HWND_TOPMOST, LWA_ALPHA, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOOWNERZORDER, SWP_NOACTIVATE, WS_EX_APPWINDOW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

pub fn show_native_overlay<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    let _ = window.set_focusable(false);
    let _ = window.set_ignore_cursor_events(true);
    apply_native_overlay_style(window);
    let _ = window.show();
    // Re-apply AFTER show: Tauri's show()/always_on_top can reassert the floating
    // window level, silently dropping us back below fullscreen apps. Re-asserting
    // level + collection behavior once the window is on-screen makes it stick.
    apply_native_overlay_style(window);
}

#[cfg(target_os = "macos")]
pub fn position_native_overlay<R: tauri::Runtime>(
    window: &tauri::WebviewWindow<R>,
    width: f64,
    _height: f64,
    shadow_inset: f64,
    bottom_offset: f64,
) -> Option<(i32, i32)> {
    use cocoa::base::id;
    use objc::{class, msg_send, sel, sel_impl};

    let raw: id = window.ns_window().ok()? as id;
    unsafe {
        let mouse_location: cocoa::foundation::NSPoint = msg_send![class!(NSEvent), mouseLocation];
        let screens: id = msg_send![class!(NSScreen), screens];
        let count: usize = msg_send![screens, count];

        let mut screen: id = std::ptr::null_mut();
        for i in 0..count {
            let candidate: id = msg_send![screens, objectAtIndex: i];
            let frame: cocoa::foundation::NSRect = msg_send![candidate, frame];
            let contains = mouse_location.x >= frame.origin.x
                && mouse_location.x <= frame.origin.x + frame.size.width
                && mouse_location.y >= frame.origin.y
                && mouse_location.y <= frame.origin.y + frame.size.height;
            if contains {
                screen = candidate;
                break;
            }
        }

        if screen.is_null() {
            screen = msg_send![class!(NSScreen), mainScreen];
        }
        if screen.is_null() {
            return None;
        }

        let visible: cocoa::foundation::NSRect = msg_send![screen, visibleFrame];
        let x = visible.origin.x + (visible.size.width - width) / 2.0;
        let y = visible.origin.y + bottom_offset - shadow_inset;
        let origin = cocoa::foundation::NSPoint::new(x, y);
        let _: () = msg_send![raw, setFrameOrigin: origin];
        Some((x.round() as i32, y.round() as i32))
    }
}

#[cfg(not(target_os = "macos"))]
pub fn position_native_overlay<R: tauri::Runtime>(
    _window: &tauri::WebviewWindow<R>,
    _width: f64,
    _height: f64,
    _shadow_inset: f64,
    _bottom_offset: f64,
) -> Option<(i32, i32)> {
    None
}

pub fn hide_native_overlay<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    let _ = window.eval("window.__overlayPrepareHide && window.__overlayPrepareHide();");
    let window = window.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(95));
        let hide_window = window.clone();
        let _ = window.run_on_main_thread(move || {
            let _ = hide_window.hide();
        });
    });
}

#[cfg(windows)]
pub fn apply_native_overlay_style<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    let Ok(hwnd) = window.hwnd() else {
        return;
    };

    unsafe {
        let mut ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        ex_style |= WS_EX_TOOLWINDOW.0 as isize;
        ex_style |= WS_EX_NOACTIVATE.0 as isize;
        ex_style |= WS_EX_LAYERED.0 as isize;
        ex_style |= WS_EX_TRANSPARENT.0 as isize;
        ex_style &= !(WS_EX_APPWINDOW.0 as isize);
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style);
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE
                | SWP_NOSIZE
                | SWP_NOACTIVATE
                | SWP_FRAMECHANGED
                | SWP_NOOWNERZORDER,
        );
    }
}

#[cfg(target_os = "macos")]
pub fn apply_native_overlay_style<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    use cocoa::base::{id, NO, YES};
    use objc::{class, msg_send, sel, sel_impl};

    let raw: id = match window.ns_window() {
        Ok(w) => w as id,
        Err(_) => return,
    };

    unsafe {
        // NSScreenSaverWindowLevel (1000) — high enough to render above macOS
        // native fullscreen windows. The previous level (3 = NSFloatingWindowLevel,
        // which is what Tauri's `always_on_top` sets) is stacked *behind* a
        // fullscreen app's window, so the overlay was invisible over a fullscreen
        // terminal even though it joined the fullscreen Space (see collection
        // behavior below). The overlay is non-interactive (ignores mouse events +
        // non-focusable), so this very high level has no input/UX downside.
        let _: () = msg_send![raw, setLevel: 1000i32];
        let _: () = msg_send![raw, setOpaque: NO];
        let clear: id = msg_send![class!(NSColor), clearColor];
        let _: () = msg_send![raw, setBackgroundColor: clear];
        let _: () = msg_send![raw, setIgnoresMouseEvents: YES];
        // NSWindowCollectionBehavior flags — ALL THREE are required on recent macOS
        // (Sonoma/Sequoia/Tahoe) for a borderless overlay to render above a native
        // fullscreen app; level alone is not enough:
        //   CanJoinAllSpaces (1<<0)   — appear in every Space incl. fullscreen Spaces
        //   Stationary      (1<<4)    — do not animate with Space switches; stays put
        //   FullScreenAuxiliary (1<<8) — may float alongside a fullscreen window
        let behavior: u64 = (1 << 0) | (1 << 4) | (1 << 8);
        let _: () = msg_send![raw, setCollectionBehavior: behavior];

        let content_view: id = msg_send![raw, contentView];
        if !content_view.is_null() {
            clear_view_background(content_view);
        }
    }
}

#[cfg(target_os = "macos")]
unsafe fn clear_view_background(view: cocoa::base::id) {
    use cocoa::base::{id, YES};
    use objc::{class, msg_send, sel, sel_impl};

    let _: () = msg_send![view, setWantsLayer: YES];
    let layer: id = msg_send![view, layer];
    if !layer.is_null() {
        let clear: id = msg_send![class!(NSColor), clearColor];
        let clear_cg_color: id = msg_send![clear, CGColor];
        let _: () = msg_send![layer, setBackgroundColor: clear_cg_color];
    }
    let subs: id = msg_send![view, subviews];
    let count: usize = msg_send![subs, count];
    for i in 0..count {
        let sub: id = msg_send![subs, objectAtIndex: i];
        clear_view_background(sub);
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn apply_native_overlay_style<R: tauri::Runtime>(_window: &tauri::WebviewWindow<R>) {}

/// Switch the app to an "accessory" (agent) activation policy at runtime.
///
/// On macOS 27 (Tahoe), a Regular app's windows CANNOT render above a native
/// fullscreen app — regardless of window level or collection behavior
/// (confirmed empirically: level=1000 + behavior=273 still hidden over a
/// fullscreen terminal). An accessory app has no Dock icon and no app menu
/// bar, but its windows (including the overlay) DO render over fullscreen.
/// The main window stays reachable via the tray menu ("显示窗口") / tray click.
#[cfg(target_os = "macos")]
pub fn set_app_accessory_policy() {
    use cocoa::base::{id, BOOL};
    use objc::{class, msg_send, sel, sel_impl};
    unsafe {
        let app: id = msg_send![class!(NSApplication), sharedApplication];
        // NSApplicationActivationPolicyAccessory = 1
        let _: BOOL = msg_send![app, setActivationPolicy: 1isize];
    }
}

#[cfg(not(target_os = "macos"))]
pub fn set_app_accessory_policy() {}
