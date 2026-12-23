//! Opens PDFs and videos in a tab, using the system's own decoders.

#[cfg(target_os = "macos")]
mod media_view;
#[cfg(target_os = "macos")]
mod pdf;
#[cfg(target_os = "macos")]
mod video;

use gpui::App;

#[cfg(target_os = "macos")]
pub fn init(cx: &mut App) {
    workspace::register_project_item::<media_view::MediaView>(cx);
}

#[cfg(not(target_os = "macos"))]
pub fn init(_: &mut App) {}
