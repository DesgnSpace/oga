//! Starts a window drag from the press itself.
//!
//! A drag region asks for the drag from the page, which takes a moment. By
//! then the pointer has usually moved, or the app has just come to the front,
//! so the "current event" Tauri hands to macOS is no longer the press, and
//! macOS does nothing.

use std::cell::RefCell;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{class, ffi, msg_send, sel};

/// `NSEventMaskLeftMouseDown`.
const LEFT_PRESSES: u64 = 1 << 1;
const LEFT_BUTTON: usize = 1;

thread_local! {
    static LAST_PRESS: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
}

extern "C-unwind" fn drag_from_the_press(this: &AnyObject, _: Sel, current: *mut AnyObject) {
    unsafe {
        // A click can be over before the request arrives, and a drag started
        // then would have nothing to end it.
        let held: usize = msg_send![class!(NSEvent), pressedMouseButtons];
        if held & LEFT_BUTTON == 0 {
            return;
        }
        let press = LAST_PRESS.with(|last| last.borrow().clone());
        let event = press
            .as_deref()
            .map_or(current.cast_const(), |press| press as *const AnyObject);
        let _: () = msg_send![super(this, class!(NSWindow)), performWindowDragWithEvent: event];
    }
}

/// Patches the main window's own class, as the windowing library makes it.
pub fn start_drags_from_the_press<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    let Ok(ns_window) = window.ns_window() else {
        return;
    };
    unsafe {
        let its_class: *const AnyClass = msg_send![ns_window.cast::<AnyObject>(), class];
        let hook: extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) = drag_from_the_press;
        let added = ffi::class_addMethod(
            its_class.cast_mut(),
            sel!(performWindowDragWithEvent:),
            std::mem::transmute::<*const (), Imp>(hook as *const ()),
            c"v@:@".as_ptr(),
        );
        // The window class already defining the method means drags from the
        // press are off, most likely after a windowing library upgrade.
        if !added.as_bool() {
            eprintln!("window drags from the press are not installed");
        }
        let remember = RcBlock::new(|event: *mut AnyObject| -> *mut AnyObject {
            LAST_PRESS.with(|last| *last.borrow_mut() = Retained::retain(event));
            event
        });
        let _: *mut AnyObject = msg_send![
            class!(NSEvent),
            addLocalMonitorForEventsMatchingMask: LEFT_PRESSES,
            handler: &*remember
        ];
    }
}
