//! Covers the whole screen with an image or video.

use gpui::{
    AnchoredPositionMode, AnyElement, AnyWindowHandle, App, Context, Focusable, KeyDownEvent,
    Point, Subscription, Window, anchored, deferred,
};
use ui::prelude::*;

/// Above everything else that is drawn on top of a window.
const LAYER_PRIORITY: usize = 1000;

/// A tab that can cover the screen.
pub(crate) trait FullScreenHost: Focusable + Sized + 'static {
    fn full_screen_mut(&mut self) -> &mut Option<FullScreen>;

    /// Tells the image or video.
    fn full_screen_changed(&mut self, is_full_screen: bool, cx: &mut Context<Self>);

    fn enter_full_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.full_screen_mut().is_some() {
            return;
        }
        let focus_handle = self.focus_handle(cx);
        window.focus(&focus_handle, cx);
        // The window stays as it is when it already covers the screen.
        let did_toggle = !window.is_fullscreen() && !window.is_simple_fullscreen();
        if did_toggle {
            window.toggle_simple_fullscreen();
        }
        let subscriptions = [
            cx.observe_window_bounds(window, |this, window, cx| {
                let is_window_restored = this.full_screen_mut().as_mut().is_some_and(|state| {
                    state.was_applied |= window.is_simple_fullscreen();
                    state.did_toggle && state.was_applied && !window.is_simple_fullscreen()
                });
                // Such as with the menu of the app.
                if is_window_restored {
                    this.leave_full_screen(window, cx);
                }
            }),
            // Whatever got the focus is covered. The focus stays where it is when the
            // window itself becomes inactive.
            cx.on_focus_out(&focus_handle, window, |this, _, window, cx| {
                if !this.focus_handle(cx).contains_focused(window, cx) {
                    this.leave_full_screen(window, cx);
                }
            }),
        ];
        *self.full_screen_mut() = Some(FullScreen {
            window: window.window_handle(),
            did_toggle,
            was_applied: false,
            _subscriptions: subscriptions,
        });
        self.full_screen_changed(true, cx);
        cx.notify();
    }

    fn leave_full_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.full_screen_mut().take() {
            state.restore(window);
            self.full_screen_changed(false, cx);
            cx.notify();
        }
    }

    /// For places that have no access to the window.
    fn leave_full_screen_later(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.full_screen_mut().take() {
            state.restore_later(cx);
            self.full_screen_changed(false, cx);
            cx.notify();
        }
    }
}

pub(crate) struct FullScreen {
    window: AnyWindowHandle,
    /// Whether the window was not covering the screen before.
    did_toggle: bool,
    /// The window only changes some time after it was asked to.
    was_applied: bool,
    _subscriptions: [Subscription; 2],
}

impl FullScreen {
    fn restore(self, window: &mut Window) {
        if should_restore(
            self.did_toggle,
            self.was_applied,
            window.is_simple_fullscreen(),
        ) {
            window.toggle_simple_fullscreen();
        }
    }

    pub(crate) fn restore_later(self, cx: &mut App) {
        cx.defer(move |cx| {
            let handle = self.window;
            // Closing the window also ends its full screen.
            handle.update(cx, |_, window, _| self.restore(window)).ok();
        });
    }
}

/// A window that was asked to cover the screen and doesn't yet will do so, unless
/// the user has already undone it.
fn should_restore(did_toggle: bool, was_applied: bool, is_covering: bool) -> bool {
    did_toggle && (is_covering || !was_applied)
}

/// Covers the window, including the parts around the tab that this is in. The keys
/// still go to the tab.
pub(crate) fn full_screen_layer(content: AnyElement, window: &Window) -> AnyElement {
    let size = window.viewport_size();
    deferred(
        anchored()
            .position_mode(AnchoredPositionMode::Window)
            .position(Point::default())
            .child(
                div()
                    .id("full-screen")
                    .relative()
                    .w(size.width)
                    .h(size.height)
                    .occlude()
                    .overflow_hidden()
                    .bg(gpui::black())
                    .child(content),
            ),
    )
    .with_priority(LAYER_PRIORITY)
    .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MediaKey {
    ToggleFullScreen,
    TogglePlayback,
    Move(isize),
}

impl MediaKey {
    pub(crate) fn from_event(event: &KeyDownEvent) -> Option<Self> {
        if event.keystroke.modifiers.modified() {
            return None;
        }
        match event.keystroke.key.as_str() {
            "f" if !event.is_held => Some(Self::ToggleFullScreen),
            "space" if !event.is_held => Some(Self::TogglePlayback),
            "left" => Some(Self::Move(-1)),
            "right" => Some(Self::Move(1)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Keystroke;

    #[test]
    fn test_only_what_was_changed_is_restored() {
        assert!(should_restore(true, true, true));
        // Leaving again before the window has changed.
        assert!(should_restore(true, false, false));
        assert!(!should_restore(true, true, false));
        assert!(!should_restore(false, true, true));
        assert!(!should_restore(false, false, false));
    }

    #[test]
    fn test_keys() {
        let key = |keystroke: &'static str, is_held| {
            let keystroke = Keystroke::parse(keystroke).expect("the keystroke should be valid");
            MediaKey::from_event(&KeyDownEvent {
                keystroke,
                is_held,
                prefer_character_input: false,
            })
        };
        assert_eq!(key("f", false), Some(MediaKey::ToggleFullScreen));
        assert_eq!(key("space", false), Some(MediaKey::TogglePlayback));
        assert_eq!(key("left", true), Some(MediaKey::Move(-1)));
        assert_eq!(key("f", true), None);
        assert_eq!(key("cmd-f", false), None);
        assert_eq!(key("g", false), None);
    }
}
