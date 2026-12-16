//! macOS window behaviour the web view lacks.

mod context_menu;
mod mouse_buttons;
mod window_drag;

pub fn install<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    window_drag::start_drags_from_the_press(window);
    context_menu::remove_browser_items(window);
    mouse_buttons::go_back_and_forward(window);
}
