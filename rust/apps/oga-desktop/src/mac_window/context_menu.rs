//! Removes the browser items the web view adds to every right-click menu.

use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{class, ffi, msg_send, sel};
use objc2_foundation::NSString;

/// Reload would restart the app's screens; there is no page history or frame.
const BROWSER_ITEMS: [&str; 4] = [
    "WKMenuItemIdentifierReload",
    "WKMenuItemIdentifierOpenFrameInNewWindow",
    "WKMenuItemIdentifierGoBack",
    "WKMenuItemIdentifierGoForward",
];

fn is_browser_item(item: *mut AnyObject) -> bool {
    let identifier: *mut NSString = unsafe { msg_send![item, identifier] };
    unsafe { identifier.as_ref() }
        .is_some_and(|identifier| BROWSER_ITEMS.contains(&identifier.to_string().as_str()))
}

fn is_separator(item: *mut AnyObject) -> bool {
    unsafe { msg_send![item, isSeparatorItem] }
}

extern "C-unwind" fn will_open_menu(
    this: &AnyObject,
    _: Sel,
    menu: *mut AnyObject,
    event: *mut AnyObject,
) {
    unsafe {
        let _: () = msg_send![super(this, class!(WKWebView)), willOpenMenu: menu, withEvent: event];
        let count: isize = msg_send![menu, numberOfItems];
        for index in (0..count).rev() {
            let item: *mut AnyObject = msg_send![menu, itemAtIndex: index];
            if is_browser_item(item) {
                let _: () = msg_send![menu, removeItemAtIndex: index];
            }
        }
        // Separators only belong between items: none at either end or side by side.
        let count: isize = msg_send![menu, numberOfItems];
        let mut follows_separator = true;
        for index in (0..count).rev() {
            let item: *mut AnyObject = msg_send![menu, itemAtIndex: index];
            let separator = is_separator(item);
            if separator && follows_separator {
                let _: () = msg_send![menu, removeItemAtIndex: index];
            }
            follows_separator = separator;
        }
        let count: isize = msg_send![menu, numberOfItems];
        if count > 0 {
            let first: *mut AnyObject = msg_send![menu, itemAtIndex: 0isize];
            if is_separator(first) {
                let _: () = msg_send![menu, removeItemAtIndex: 0isize];
            }
        }
    }
}

/// All web views share one class, whose name changes between wry versions.
pub fn remove_browser_items<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    let _ = window.with_webview(|view| unsafe {
        let web_view = view.inner().cast::<AnyObject>();
        let its_class: *const AnyClass = msg_send![web_view, class];
        let hook: extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject, *mut AnyObject) =
            will_open_menu;
        let added = ffi::class_addMethod(
            its_class.cast_mut(),
            sel!(willOpenMenu:withEvent:),
            std::mem::transmute::<*const (), Imp>(hook as *const ()),
            c"v@:@@".as_ptr(),
        );
        // NO means the class already has the method, e.g. after a wry upgrade.
        if !added.as_bool() {
            eprintln!("right-click menu clean-up is not installed");
        }
    });
}
