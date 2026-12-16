//! macOS window behaviour the web view does not give on its own: drags that
//! start on the first press, a right-click menu without browser items, and
//! the mouse's side buttons moving back and forward.

mod context_menu;
mod mouse_buttons;
mod window_drag;

pub fn install<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    window_drag::start_drags_from_the_press(window);
    context_menu::remove_browser_items(window);
    mouse_buttons::go_back_and_forward(window);
}
