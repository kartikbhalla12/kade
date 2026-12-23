use crate::media_view::render_error;
use anyhow::{Context as _, Result};
use gpui::{
    App, Bounds, Context, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ObjectFit, Pixels, Render, SharedString, Window, actions, canvas, relative, surface,
};
use objc2::{AnyThread as _, MainThreadMarker, rc::Retained, runtime::AnyObject};
use objc2_av_foundation::{
    AVMediaTypeVideo, AVPlayer, AVPlayerItem, AVPlayerItemStatus, AVPlayerItemVideoOutput,
    AVVideoComposition,
};
use objc2_core_foundation::{CFRetained, CGAffineTransform};
use objc2_core_media::{CMTime, kCMTimeZero};
use objc2_core_video::{
    CVPixelBuffer, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};
use std::{
    cell::Cell,
    path::Path,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use ui::{Tooltip, prelude::*};

actions!(
    video_player,
    [
        /// Plays or pauses the video.
        TogglePlayback,
    ]
);

/// Precise enough to land on any frame.
const TIME_SCALE: i32 = 600;
/// How long frames from before a video was turned can still arrive.
const ROTATION_SETTLE_TIME: Duration = Duration::from_secs(1);

struct Player {
    player: Retained<AVPlayer>,
    item: Retained<AVPlayerItem>,
    output: Retained<AVPlayerItemVideoOutput>,
}

impl Player {
    fn new(path: &Path) -> Result<Self> {
        let main_thread = MainThreadMarker::new().context("not on the main thread")?;
        let path = path.to_str().context("the path is not valid text")?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));

        // SAFETY: These are constant strings of CoreVideo, which are the same
        // type as Foundation's strings.
        let (format_key, metal_key): (&NSString, &NSString) = unsafe {
            (
                &*(kCVPixelBufferPixelFormatTypeKey as *const _ as *const NSString),
                &*(kCVPixelBufferMetalCompatibilityKey as *const _ as *const NSString),
            )
        };
        // The only format that gpui can draw.
        let format = NSNumber::new_u32(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange);
        let metal = NSNumber::new_bool(true);
        let attributes: Retained<NSDictionary<NSString, AnyObject>> =
            NSDictionary::from_slices(&[format_key, metal_key], &[&*format, &*metal]);

        // SAFETY: This is the main thread, and the attributes have the types
        // that CoreVideo documents for these keys.
        unsafe {
            let output = AVPlayerItemVideoOutput::initWithPixelBufferAttributes(
                AVPlayerItemVideoOutput::alloc(),
                Some(&attributes),
            );
            let item = AVPlayerItem::playerItemWithURL(&url, main_thread);
            item.addOutput(&output);
            let player = AVPlayer::playerWithPlayerItem(Some(&item), main_thread);
            Ok(Self {
                player,
                item,
                output,
            })
        }
    }

    fn is_playing(&self) -> bool {
        // SAFETY: The player is only used on the main thread, here and below.
        unsafe { self.player.rate() != 0. }
    }

    fn status(&self) -> AVPlayerItemStatus {
        unsafe { self.item.status() }
    }

    fn error(&self) -> SharedString {
        unsafe { self.item.error() }
            .map(|error| error.localizedDescription().to_string())
            .unwrap_or_else(|| "the format is not supported".to_string())
            .into()
    }

    fn position(&self) -> f64 {
        finite_seconds(unsafe { self.player.currentTime().seconds() })
    }

    fn duration(&self) -> f64 {
        finite_seconds(unsafe { self.item.duration().seconds() })
    }

    fn seek(&self, seconds: f64) {
        unsafe {
            self.player.seekToTime_toleranceBefore_toleranceAfter(
                CMTime::with_seconds(seconds, TIME_SCALE),
                kCMTimeZero,
                kCMTimeZero,
            );
        }
    }

    /// Phones save upright videos sideways, with a note to turn them. The output
    /// ignores that note unless the video goes through a composition. Returns
    /// whether the video had to be turned.
    #[allow(deprecated, reason = "the tracks are loaded once the item is ready")]
    fn apply_rotation(&self) -> bool {
        unsafe {
            let asset = self.item.asset();
            let Some(video) = AVMediaTypeVideo else {
                return false;
            };
            let is_turned = asset
                .tracksWithMediaType(video)
                .firstObject()
                .is_some_and(|track| {
                    let CGAffineTransform { a, b, c, d, .. } = track.preferredTransform();
                    (a, b, c, d) != (1., 0., 0., 1.)
                });
            if is_turned {
                let composition = AVVideoComposition::videoCompositionWithPropertiesOfAsset(&asset);
                self.item.setVideoComposition(Some(&composition));
                // A paused video is only drawn again after seeking.
                self.seek(self.position());
            }
            is_turned
        }
    }

    fn take_new_frame(&self) -> Option<CFRetained<CVPixelBuffer>> {
        unsafe {
            let time = self.player.currentTime();
            if !self.output.hasNewPixelBufferForItemTime(time) {
                return None;
            }
            self.output
                .copyPixelBufferForItemTime_itemTimeForDisplay(time, std::ptr::null_mut())
                .map(Into::into)
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe { self.player.pause() };
    }
}

fn finite_seconds(seconds: f64) -> f64 {
    if seconds.is_finite() {
        seconds.max(0.)
    } else {
        0.
    }
}

pub(crate) struct VideoView {
    abs_path: Arc<Path>,
    player: Result<Player, SharedString>,
    is_ready: bool,
    frame: Option<CFRetained<CVPixelBuffer>>,
    /// The picture is outdated, although the video is paused.
    awaits_frame: bool,
    rotation_settles_at: Option<Instant>,
    is_muted: bool,
    /// Whether to go on playing once the user lets go of the seek bar.
    scrubbing: Option<bool>,
    seek_bar_bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl VideoView {
    pub(crate) fn new(abs_path: Arc<Path>, _: &mut Context<Self>) -> Self {
        let player = Player::new(&abs_path).map_err(|error| error.to_string().into());
        Self {
            abs_path,
            player,
            is_ready: false,
            frame: None,
            awaits_frame: true,
            rotation_settles_at: None,
            is_muted: false,
            scrubbing: None,
            seek_bar_bounds: Rc::default(),
        }
    }

    pub(crate) fn pause(&mut self, cx: &mut Context<Self>) {
        if let Ok(player) = &self.player {
            unsafe { player.player.pause() };
        }
        cx.notify();
    }

    pub(crate) fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        let Ok(player) = &self.player else {
            return;
        };
        if player.is_playing() {
            unsafe { player.player.pause() };
        } else {
            let duration = player.duration();
            if duration > 0. && player.position() >= duration - 0.05 {
                player.seek(0.);
            }
            unsafe { player.player.play() };
        }
        cx.notify();
    }

    fn toggle_muted(&mut self, cx: &mut Context<Self>) {
        self.is_muted = !self.is_muted;
        if let Ok(player) = &self.player {
            unsafe { player.player.setMuted(self.is_muted) };
        }
        cx.notify();
    }

    fn start_scrubbing(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let Ok(player) = &self.player else {
            return;
        };
        self.scrubbing = Some(player.is_playing());
        unsafe { player.player.pause() };
        self.scrub_to(event.position.x, cx);
    }

    fn scrub_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Ok(player) = &self.player else {
            return;
        };
        let fraction = fraction_along(self.seek_bar_bounds.get(), x);
        player.seek(player.duration() * fraction as f64);
        self.awaits_frame = true;
        cx.notify();
    }

    fn stop_scrubbing(&mut self, cx: &mut Context<Self>) {
        if self.scrubbing.take() == Some(true)
            && let Ok(player) = &self.player
        {
            unsafe { player.player.play() };
        }
        cx.notify();
    }

    fn render_controls(
        &self,
        is_playing: bool,
        position: f64,
        duration: f64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let progress = if duration > 0. {
            (position / duration).clamp(0., 1.) as f32
        } else {
            0.
        };
        let colors = cx.theme().colors();
        let bounds = self.seek_bar_bounds.clone();
        h_flex()
            .flex_none()
            .w_full()
            .px_3()
            .py_1p5()
            .gap_2()
            .child(
                IconButton::new(
                    "video-toggle-playback",
                    if is_playing {
                        IconName::DebugPause
                    } else {
                        IconName::PlayFilled
                    },
                )
                .icon_size(IconSize::Small)
                .tooltip(Tooltip::for_action_title(
                    if is_playing { "Pause" } else { "Play" },
                    &TogglePlayback,
                ))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_playback(cx))),
            )
            .child(
                div()
                    .id("video-seek-bar")
                    .relative()
                    .flex_1()
                    .h_4()
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(
                        canvas(move |new, _, _: &mut App| bounds.set(new), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .child(
                        div()
                            .w_full()
                            .h_1()
                            .rounded_full()
                            .bg(colors.element_background)
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .w(relative(progress))
                                    .bg(colors.text_accent),
                            ),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            this.start_scrubbing(event, cx)
                        }),
                    ),
            )
            .child(
                Label::new(format!(
                    "{} / {}",
                    format_time(position),
                    format_time(duration)
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .child(
                IconButton::new(
                    "video-toggle-muted",
                    if self.is_muted {
                        IconName::AudioOff
                    } else {
                        IconName::AudioOn
                    },
                )
                .icon_size(IconSize::Small)
                .tooltip(Tooltip::text(if self.is_muted { "Unmute" } else { "Mute" }))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_muted(cx))),
            )
    }
}

impl Render for VideoView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let failure = match &self.player {
            Err(error) => Some(error.clone()),
            Ok(player) if player.status() == AVPlayerItemStatus::Failed => Some(player.error()),
            Ok(_) => None,
        };
        if let Some(error) = failure {
            return render_error("Could not play this video", error, self.abs_path.clone());
        }
        let Ok(player) = &self.player else {
            return gpui::Empty.into_any_element();
        };
        if !self.is_ready && player.status() == AVPlayerItemStatus::ReadyToPlay {
            self.is_ready = true;
            if player.apply_rotation() {
                self.rotation_settles_at = Some(Instant::now() + ROTATION_SETTLE_TIME);
            }
        }
        if let Some(frame) = player.take_new_frame() {
            self.frame = Some(frame);
            self.awaits_frame = !self.is_ready;
        }
        let is_settling = self
            .rotation_settles_at
            .is_some_and(|settles_at| Instant::now() < settles_at);
        let is_playing = player.is_playing();
        if is_playing || self.awaits_frame || is_settling {
            window.request_animation_frame();
        }
        let (position, duration) = (player.position(), player.duration());

        v_flex()
            .size_full()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.scrubbing.is_some() {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.scrub_to(event.position.x, cx);
                    } else {
                        this.stop_scrubbing(cx);
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.scrubbing.is_some() {
                        this.stop_scrubbing(cx);
                    }
                }),
            )
            .child(
                div()
                    .id("video-frame")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p_4()
                    .when_some(self.frame.clone(), |this, frame| {
                        this.child(surface(frame).object_fit(ObjectFit::Contain).size_full())
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_playback(cx))),
            )
            .child(self.render_controls(is_playing, position, duration, cx))
            .into_any_element()
    }
}

fn fraction_along(bounds: Bounds<Pixels>, x: Pixels) -> f32 {
    if bounds.size.width <= Pixels::ZERO {
        return 0.;
    }
    ((x - bounds.left()) / bounds.size.width).clamp(0., 1.)
}

fn format_time(seconds: f64) -> String {
    let seconds = seconds as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn test_seek_bar() {
        let bounds = Bounds::new(point(px(100.), px(0.)), size(px(200.), px(10.)));
        assert_eq!(fraction_along(bounds, px(150.)), 0.25);
        assert_eq!(fraction_along(bounds, px(0.)), 0.);
        assert_eq!(fraction_along(bounds, px(900.)), 1.);
        assert_eq!(fraction_along(Bounds::default(), px(5.)), 0.);

        assert_eq!(format_time(0.), "0:00");
        assert_eq!(format_time(65.9), "1:05");
        assert_eq!(format_time(3725.), "1:02:05");
        assert_eq!(finite_seconds(f64::NAN), 0.);
    }
}
