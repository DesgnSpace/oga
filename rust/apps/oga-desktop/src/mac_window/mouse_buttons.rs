//! The side buttons many mice have go back and forward, as they do in a
//! browser.
//!
//! macOS gives those buttons to the window rather than the page, so they are
//! watched for here and sent to the page as the Back and Forward menu
//! commands. With no driver they arrive as buttons 3 and 4; drivers such as
//! Logi Options+ send them as a swipe instead, back as a swipe to the right.

use block2::RcBlock;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use tauri::Emitter;

use crate::commands::{MENU_EVENT, MenuCommand};

/// `NSEventMaskOtherMouseDown` and `NSEventMaskOtherMouseUp`: a button other
/// than left and right pressed or let go. Both are kept from the web view, so
/// it never sees a press without its release.
const OTHER_PRESSES: u64 = 1 << 25;
const OTHER_RELEASES: u64 = 1 << 26;
/// `NSEventTypeOtherMouseUp`: the release is the one that moves.
const OTHER_RELEASE: usize = 26;
/// `NSEventMaskSwipe`, and the `NSEventTypeSwipe` it watches for.
const SWIPES: u64 = 1 << 31;
const SWIPE: usize = 31;
const BACK_BUTTON: isize = 3;
const FORWARD_BUTTON: isize = 4;

fn is_side_button(event: *mut AnyObject) -> bool {
    let button: isize = unsafe { msg_send![event, buttonNumber] };
    button == BACK_BUTTON || button == FORWARD_BUTTON
}

fn travel_for(event: *mut AnyObject) -> Option<MenuCommand> {
    let kind: usize = unsafe { msg_send![event, type] };
    if kind == SWIPE {
        let across: f64 = unsafe { msg_send![event, deltaX] };
        if across < 0.0 {
            return Some(MenuCommand::HistoryBack);
        }
        if across > 0.0 {
            return Some(MenuCommand::HistoryForward);
        }
        return None;
    }
    let button: isize = unsafe { msg_send![event, buttonNumber] };
    match button {
        BACK_BUTTON => Some(MenuCommand::HistoryBack),
        FORWARD_BUTTON => Some(MenuCommand::HistoryForward),
        _ => None,
    }
}

pub fn go_back_and_forward<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    let Ok(ns_window) = window.ns_window() else {
        return;
    };
    let main = ns_window as usize;
    let window = window.clone();
    let watch = RcBlock::new(move |event: *mut AnyObject| -> *mut AnyObject {
        let from: *mut AnyObject = unsafe { msg_send![event, window] };
        if from as usize != main {
            return event;
        }
        let kind: usize = unsafe { msg_send![event, type] };
        let is_press = kind != SWIPE && kind != OTHER_RELEASE;
        if is_press {
            return if is_side_button(event) {
                std::ptr::null_mut()
            } else {
                event
            };
        }
        let Some(command) = travel_for(event) else {
            return event;
        };
        let _ = window.emit(MENU_EVENT, command);
        // Handled here, so the web view does not also act on it.
        std::ptr::null_mut()
    });
    unsafe {
        let _: *mut AnyObject = msg_send![
            class!(NSEvent),
            addLocalMonitorForEventsMatchingMask: OTHER_PRESSES | OTHER_RELEASES | SWIPES,
            handler: &*watch
        ];
    }
}
