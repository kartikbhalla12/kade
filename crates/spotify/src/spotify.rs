mod account;
mod library;
#[cfg(target_os = "macos")]
mod playback_changes;
mod player;
mod player_popover;
mod spotify_button;
mod web_api;

pub use spotify_button::SpotifyButton;

use gpui::App;

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlaybackChange {
    /// Spotify also reports this when it quits.
    Stopped,
    Changed,
}

/// Spotify can only be controlled on macOS. Elsewhere, the button stays hidden.
pub fn init(cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        use util::ResultExt as _;

        if let Some(changes) = playback_changes::listen().log_err() {
            player::Player::set_global(changes, cx);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = cx;
}
