//! macOS-specific app delegate hooks to prevent termination when the last
//! window is hidden, to recreate (show) windows when the Dock icon is
//! clicked or the app is reactivated, and to take the files Finder asks the
//! app to open.
//!
//! # Safety Note
//!
//! This function uses `class_addMethod` + `std::mem::transmute` to modify
//! `WinitApplicationDelegate` at runtime. If winit's delegate class layout or
//! method signatures change in a future version, this invokes undefined
//! behavior. Monitor winit changelogs closely and consider upstreaming the
//! needed hooks.

// objc FFI: method-IMP transmutes (no clean named target type) and selector
// type-encoding strings that read clearest as raw nul-terminated literals.
#![allow(clippy::missing_transmute_annotations, clippy::manual_c_str_literals)]

use objc::runtime::{BOOL, NO, Object};
use objc::{msg_send, sel, sel_impl};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use winit::event_loop::EventLoopProxy;

use super::WindowAction;

static PROXY: OnceLock<EventLoopProxy<WindowAction>> = OnceLock::new();

/// Files Finder handed over, waiting for the app to take them.
/// ponytail: polled by the app each frame, no wake-up; the event loop runs
/// on `ControlFlow::Poll`, so the next frame is never far off.
static OPENED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

pub(crate) fn take_opened_files() -> Vec<PathBuf> {
    std::mem::take(&mut *OPENED.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The file paths in an `NSArray<NSURL *>`; anything that isn't a file URL
/// is skipped.
///
/// # Safety
/// `urls` must be nil or an `NSArray` of `NSURL`s.
unsafe fn paths_from_urls(urls: *mut Object) -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    if urls.is_null() {
        return Vec::new();
    }
    let count: usize = unsafe { msg_send![urls, count] };
    (0..count)
        .filter_map(|i| unsafe {
            let url: *mut Object = msg_send![urls, objectAtIndex: i];
            let is_file: BOOL = msg_send![url, isFileURL];
            if url.is_null() || is_file == NO {
                return None;
            }
            // The path for POSIX calls. It comes back decomposed (`é` as `e`
            // and an accent), which APFS treats as the same name.
            let fs: *const std::os::raw::c_char = msg_send![url, fileSystemRepresentation];
            if fs.is_null() {
                return None;
            }
            let bytes = std::ffi::CStr::from_ptr(fs).to_bytes();
            Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
        })
        .collect()
}

pub fn set_proxy(proxy: EventLoopProxy<WindowAction>) {
    let _ = PROXY.set(proxy);
}

pub fn setup_macos_app_delegate() {
    use objc::runtime::{Class, Sel, YES, class_addMethod};
    use std::mem;
    use std::os::raw::c_char;

    extern "C" fn should_terminate_after_last_window_closed(
        _self: &Object,
        _sel: Sel,
        _sender: *mut Object,
    ) -> BOOL {
        NO
    }

    extern "C" fn should_handle_reopen(
        _self: &Object,
        _sel: Sel,
        _sender: *mut Object,
        has_visible_windows: BOOL,
    ) -> BOOL {
        // Only show windows when none are currently visible; clicking the
        // Dock icon when windows are already on screen is a no-op.
        if has_visible_windows == NO
            && let Some(proxy) = PROXY.get()
        {
            let _ = proxy.send_event(WindowAction::RecreateWindows);
        }
        YES
    }

    // A Finder double-click, a drop on the Dock icon or `open -a`: at launch
    // this lands before the first frame, so the app can open the file
    // instead of whatever it would have started with.
    extern "C" fn open_urls(_self: &Object, _sel: Sel, _app: *mut Object, urls: *mut Object) {
        // SAFETY: AppKit passes an `NSArray<NSURL *>`.
        let paths = unsafe { paths_from_urls(urls) };
        OPENED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(paths);
        // The app polls from its UI pass, which only runs while the control
        // window is up. An open with every window closed doesn't come as a
        // reopen, so bring them back here too. Before launch has made any
        // window, this is a no-op.
        if let Some(proxy) = PROXY.get() {
            let _ = proxy.send_event(WindowAction::RecreateWindows);
        }
    }

    unsafe {
        let Some(delegate_class) = Class::get("WinitApplicationDelegate") else {
            log::warn!(
                "WinitApplicationDelegate class not found — \
                 macOS window lifecycle hooks not installed. \
                 App will quit when the last window is closed."
            );
            return;
        };

        let cls = delegate_class as *const _ as *mut Class;

        let enc = "c@:@\0".as_ptr() as *const c_char;
        class_addMethod(
            cls,
            sel!(applicationShouldTerminateAfterLastWindowClosed:),
            mem::transmute::<extern "C" fn(&Object, Sel, *mut Object) -> BOOL, _>(
                should_terminate_after_last_window_closed,
            ),
            enc,
        );

        let enc2 = "c@:@c\0".as_ptr() as *const c_char;
        class_addMethod(
            cls,
            sel!(applicationShouldHandleReopen:hasVisibleWindows:),
            mem::transmute::<extern "C" fn(&Object, Sel, *mut Object, BOOL) -> BOOL, _>(
                should_handle_reopen,
            ),
            enc2,
        );

        let enc3 = "v@:@@\0".as_ptr() as *const c_char;
        class_addMethod(
            cls,
            sel!(application:openURLs:),
            mem::transmute::<extern "C" fn(&Object, Sel, *mut Object, *mut Object), _>(open_urls),
            enc3,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc::{class, msg_send};

    unsafe fn ns_string(s: &str) -> *mut Object {
        let c = std::ffi::CString::new(s).unwrap();
        unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
    }

    /// Finder hands over URLs; the app needs a path that reaches the same
    /// file, spaces and accents included, and a web URL is not a file to open.
    #[test]
    fn file_urls_become_paths_and_web_urls_are_skipped() {
        let dir = std::env::temp_dir().join(format!("rustjay-open-{}", std::process::id()));
        let show = dir.join("Café Set.kovvboj");
        std::fs::create_dir_all(&show).unwrap();
        let paths = unsafe {
            let file: *mut Object =
                msg_send![class!(NSURL), fileURLWithPath: ns_string(show.to_str().unwrap())];
            let web: *mut Object =
                msg_send![class!(NSURL), URLWithString: ns_string("https://example.com/x")];
            let urls: *mut Object = msg_send![class!(NSMutableArray), array];
            let _: () = msg_send![urls, addObject: file];
            let _: () = msg_send![urls, addObject: web];
            paths_from_urls(urls)
        };
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(paths.len(), 1, "only the file URL: {paths:?}");
        assert_eq!(
            paths[0].file_name().map(|n| n.len()),
            Some("Cafe\u{301} Set.kovvboj".len()),
            "spaces and the accent survive, decomposed"
        );
        assert_eq!(paths[0].parent(), show.parent());
        assert!(unsafe { paths_from_urls(std::ptr::null_mut()) }.is_empty());
    }

    #[test]
    fn opened_files_are_handed_out_once() {
        OPENED.lock().unwrap().push(PathBuf::from("/a.kovvboj"));
        assert_eq!(take_opened_files(), vec![PathBuf::from("/a.kovvboj")]);
        assert!(take_opened_files().is_empty());
    }
}
