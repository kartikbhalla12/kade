use crate::media_view::render_error;
use anyhow::{Context as _, Result};
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Bounds, ClickEvent, Context, EventEmitter, Hsla,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels,
    Point, Render, SharedString, Task, Window, actions, canvas, linear_color_stop, linear_gradient,
    relative, surface,
};
use objc2::{AnyThread as _, MainThreadMarker, class, msg_send, rc::Retained, runtime::AnyObject};
use objc2_av_foundation::{
    AVMediaTypeVideo, AVPlayer, AVPlayerItem, AVPlayerItemStatus, AVPlayerItemVideoOutput,
    AVURLAsset, AVVideoComposition,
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
use ui::{CommonAnimationExt as _, Tooltip, prelude::*};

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
const FRAME_CHECK_INTERVAL: Duration = Duration::from_millis(8);
const LOADING_CHECK_INTERVAL: Duration = Duration::from_millis(50);
/// How often the position is shown while the picture stays the same.
const POSITION_INTERVAL: Duration = Duration::from_millis(250);
/// How long a video may stand still while it should play.
const STALL_TIME: Duration = Duration::from_secs(15);
/// How long the controls stay in full screen after the mouse was moved.
const CONTROLS_TIME: Duration = Duration::from_secs(2);
const CONTROLS_FADE_TIME: Duration = Duration::from_millis(250);

struct Player {
    player: Retained<AVPlayer>,
    item: Retained<AVPlayerItem>,
    output: Retained<AVPlayerItemVideoOutput>,
}

impl Player {
    fn from_path(path: &Path) -> Result<Self> {
        let path = path.to_str().context("the path is not valid text")?;
        Self::new(&NSURL::fileURLWithPath(&NSString::from_str(path)), None)
    }

    /// The errors never hold the address, because it can give access to the video.
    fn from_url(url: &str, name: &Path) -> Result<Self> {
        anyhow::ensure!(
            url.starts_with("https://"),
            "the address of the video is not encrypted"
        );
        let url = NSURL::URLWithString(&NSString::from_str(url))
            .context("the address of the video is not valid")?;
        Self::new(&url, content_type(name))
    }

    /// Without a content type, the player goes by the end of the address and by what
    /// the server says, and refuses a video when neither tells it the format.
    fn new(url: &NSURL, content_type: Option<&str>) -> Result<Self> {
        let main_thread = MainThreadMarker::new().context("not on the main thread")?;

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
            let item = match content_type {
                Some(content_type) => {
                    // The value of `AVURLAssetOverrideMIMETypeKey`. The constant itself is
                    // missing on macOS 13, where using it would keep Kade from starting.
                    let key = NSString::from_str("AVURLAssetOutOfBandMIMETypeKey");
                    let content_type = NSString::from_str(content_type);
                    let options: Retained<NSDictionary<NSString, AnyObject>> =
                        NSDictionary::from_slices(&[&*key], &[&*content_type]);
                    let asset = AVURLAsset::URLAssetWithURL_options(url, Some(&options));
                    AVPlayerItem::playerItemWithAsset(&asset, main_thread)
                }
                None => AVPlayerItem::playerItemWithURL(url, main_thread),
            };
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

    /// Leaves out the description, which can hold the address.
    fn error_code(&self) -> String {
        unsafe { self.item.error() }
            .map(|error| format!("{} {}", error.domain(), error.code()))
            .unwrap_or_else(|| "no reason given".to_string())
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

    fn has_new_frame(&self) -> bool {
        unsafe {
            self.output
                .hasNewPixelBufferForItemTime(self.player.currentTime())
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

fn content_type(name: &Path) -> Option<&'static str> {
    match name.extension()?.to_str()?.to_lowercase().as_str() {
        "mp4" => Some("video/mp4"),
        "m4v" => Some("video/x-m4v"),
        "mov" => Some("video/quicktime"),
        _ => None,
    }
}

fn finite_seconds(seconds: f64) -> f64 {
    if seconds.is_finite() {
        seconds.max(0.)
    } else {
        0.
    }
}

pub enum VideoEvent {
    /// It can't be played. Only sent by videos that are embedded, which show nothing
    /// in this case.
    Failed,
    /// It should play, but nothing has arrived for a while.
    Stalled,
    DoubleClicked,
}

/// Lets another player go on where this one is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Playback {
    pub position: f64,
    pub is_playing: bool,
    pub is_muted: bool,
}

/// Lies over a video that covers the whole screen.
struct FullScreenControls {
    title: SharedString,
    are_shown: bool,
    /// Changes whenever they are shown or hidden, which starts the fading.
    change: usize,
    mouse_position: Option<Point<Pixels>>,
    _hide: Task<()>,
}

/// macOS shows it again by itself once the mouse is moved.
fn hide_mouse_pointer() {
    if MainThreadMarker::new().is_some() {
        // SAFETY: This is the main thread, and the method takes a boolean.
        unsafe {
            let _: () = msg_send![class!(NSCursor), setHiddenUntilMouseMoves: true];
        }
    }
}

/// What a video needs to be part of another view.
struct Embedding {
    render_actions: Box<dyn Fn(&mut Window, &mut App) -> AnyElement>,
    /// Waits for the next picture. Drawing this view draws the views around it as
    /// well, so that should not happen more often than the picture changes.
    frame_check: Option<Task<()>>,
    has_failed: bool,
    has_stalled: bool,
    /// The last position that was new, and when the video got there.
    progress: (f64, Instant),
    full_screen: Option<FullScreenControls>,
}

pub struct VideoView {
    /// Where the video is, unless it is embedded.
    abs_path: Option<Arc<Path>>,
    embedding: Option<Embedding>,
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
    /// Applied once the video is ready.
    restored: Option<Playback>,
    /// What a click changed, for the case that it becomes a double click.
    before_click: Option<Playback>,
}

impl VideoView {
    /// Fills a tab.
    pub(crate) fn new(abs_path: Arc<Path>, _: &mut Context<Self>) -> Self {
        Self::with_player(Player::from_path(&abs_path), Some(abs_path), None)
    }

    /// Shows a video in another view, paused at first. The actions are added to the
    /// controls.
    pub fn from_path(
        path: &Path,
        render_actions: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::embedded(Player::from_path(path), render_actions, cx)
    }

    /// Like [`Self::from_path`], for a video that is loaded while it plays. Only
    /// the player keeps the address. The format comes from the end of the name.
    pub fn from_url(
        url: &str,
        name: &Path,
        render_actions: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::embedded(Player::from_url(url, name), render_actions, cx)
    }

    fn embedded(
        player: Result<Player>,
        render_actions: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let embedding = Embedding {
            render_actions: Box::new(render_actions),
            frame_check: None,
            has_failed: false,
            has_stalled: false,
            progress: (0., Instant::now()),
            full_screen: None,
        };
        let mut this = Self::with_player(player, None, Some(embedding));
        // Failures are noticed even if this is not visible yet.
        this.check_for_frame(cx);
        this
    }

    fn with_player(
        player: Result<Player>,
        abs_path: Option<Arc<Path>>,
        embedding: Option<Embedding>,
    ) -> Self {
        Self {
            abs_path,
            embedding,
            player: player.map_err(|error| error.to_string().into()),
            is_ready: false,
            frame: None,
            awaits_frame: true,
            rotation_settles_at: None,
            is_muted: false,
            scrubbing: None,
            seek_bar_bounds: Rc::default(),
            restored: None,
            before_click: None,
        }
    }

    pub fn playback(&self) -> Playback {
        if let Some(restored) = self.restored {
            return restored;
        }
        Playback {
            position: self.player.as_ref().map_or(0., Player::position),
            is_playing: self.player.as_ref().is_ok_and(Player::is_playing),
            is_muted: self.is_muted,
        }
    }

    /// Goes on like another player once this one is ready.
    pub fn restore(&mut self, playback: Playback, cx: &mut Context<Self>) {
        self.restored = Some(playback);
        if self.is_ready {
            self.apply_restored();
        }
        cx.notify();
    }

    fn apply_restored(&mut self) {
        let Some(playback) = self.restored.take() else {
            return;
        };
        self.is_muted = playback.is_muted;
        self.awaits_frame = true;
        if let Ok(player) = &self.player {
            unsafe { player.player.setMuted(playback.is_muted) };
            if playback.position > 0. {
                player.seek(playback.position);
            }
        }
        if playback.is_playing {
            self.start();
        }
    }

    /// Whether it could be played at some point, even if that failed later.
    pub fn was_ready(&self) -> bool {
        self.is_ready
    }

    fn start(&mut self) {
        let Ok(player) = &self.player else {
            return;
        };
        if let Some(embedding) = &mut self.embedding {
            embedding.progress = (player.position(), Instant::now());
        }
        unsafe { player.player.play() };
    }

    /// Puts the controls over the picture and the title above it, for a video that
    /// covers the whole screen. Only for embedded videos.
    pub fn set_full_screen(&mut self, title: Option<SharedString>, cx: &mut Context<Self>) {
        if let Some(embedding) = &mut self.embedding {
            embedding.full_screen = title.map(|title| FullScreenControls {
                title,
                are_shown: true,
                change: 0,
                mouse_position: None,
                _hide: Task::ready(()),
            });
        }
        self.show_controls(cx);
        cx.notify();
    }

    /// Shows the controls in full screen, until nothing happens for a while.
    fn show_controls(&mut self, cx: &mut Context<Self>) {
        let Some(controls) = self
            .embedding
            .as_mut()
            .and_then(|embedding| embedding.full_screen.as_mut())
        else {
            return;
        };
        if !controls.are_shown {
            controls.are_shown = true;
            controls.change += 1;
            cx.notify();
        }
        controls._hide = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONTROLS_TIME).await;
            this.update(cx, |this, cx| {
                // They are shown again, and this starts over, when it goes on playing.
                if !this.playback().is_playing || this.scrubbing.is_some() {
                    return;
                }
                if let Some(controls) = this
                    .embedding
                    .as_mut()
                    .and_then(|embedding| embedding.full_screen.as_mut())
                {
                    controls.are_shown = false;
                    controls.change += 1;
                    if cx.active_window().is_some() {
                        hide_mouse_pointer();
                    }
                    cx.notify();
                }
            })
            .ok();
        });
    }

    fn mouse_moved(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let has_moved = self
            .embedding
            .as_mut()
            .and_then(|embedding| embedding.full_screen.as_mut())
            .is_some_and(|controls| {
                controls
                    .mouse_position
                    .replace(event.position)
                    .is_none_or(|previous| previous != event.position)
            });
        if has_moved {
            self.show_controls(cx);
        }
        if self.scrubbing.is_some() {
            if event.pressed_button == Some(MouseButton::Left) {
                self.scrub_to(event.position.x, cx);
            } else {
                self.stop_scrubbing(cx);
            }
        }
    }

    /// The first click already plays or pauses, so that it takes effect at once. A
    /// second one takes that back.
    fn clicked(&mut self, event: &ClickEvent, cx: &mut Context<Self>) {
        if self.embedding.is_none() {
            self.toggle_playback(cx);
            return;
        }
        match event.click_count() {
            0 | 1 => {
                self.before_click = Some(self.playback());
                self.toggle_playback(cx);
            }
            2 => {
                if let Some(before) = self.before_click.take()
                    && before.is_playing != self.playback().is_playing
                {
                    if before.is_playing {
                        self.play(cx);
                    } else {
                        self.pause(cx);
                        if self.is_ready
                            && let Ok(player) = &self.player
                        {
                            player.seek(before.position);
                            self.awaits_frame = true;
                        }
                    }
                }
                cx.emit(VideoEvent::DoubleClicked);
            }
            _ => {}
        }
    }

    /// Draws this again once there is something new to see.
    fn check_for_frame(&mut self, cx: &mut Context<Self>) {
        let Some(embedding) = &mut self.embedding else {
            return;
        };
        if embedding.frame_check.is_some() || embedding.has_failed {
            return;
        }
        embedding.frame_check = Some(cx.spawn(async move |this, cx| {
            let started_at = Instant::now();
            let mut interval = FRAME_CHECK_INTERVAL;
            loop {
                cx.background_executor().timer(interval).await;
                let next_interval = this.update(cx, |this, cx| {
                    let next_interval = this.next_frame_check(started_at.elapsed());
                    if next_interval.is_none() {
                        this.finish_frame_check(cx);
                    }
                    next_interval
                });
                match next_interval {
                    Ok(Some(next_interval)) => interval = next_interval,
                    Ok(None) | Err(_) => break,
                }
            }
        }));
    }

    /// When to look again, or `None` if there is something to show.
    fn next_frame_check(&self, elapsed: Duration) -> Option<Duration> {
        let player = self.player.as_ref().ok()?;
        match player.status() {
            AVPlayerItemStatus::Failed => None,
            AVPlayerItemStatus::ReadyToPlay => {
                let is_done =
                    !self.is_ready || player.has_new_frame() || elapsed >= POSITION_INTERVAL;
                (!is_done).then_some(FRAME_CHECK_INTERVAL)
            }
            _ => Some(LOADING_CHECK_INTERVAL),
        }
    }

    fn finish_frame_check(&mut self, cx: &mut Context<Self>) {
        let has_failed = match &self.player {
            Ok(player) => {
                let has_failed = player.status() == AVPlayerItemStatus::Failed;
                if has_failed {
                    log::warn!("Could not play a video: {}", player.error_code());
                }
                has_failed
            }
            Err(_) => true,
        };
        let playback = self.playback();
        let duration = self.player.as_ref().map_or(0., Player::duration);
        let mut has_stalled = false;
        if let Some(embedding) = &mut self.embedding {
            embedding.frame_check = None;
            embedding.has_failed = has_failed;
            let (last_position, changed_at) = embedding.progress;
            if playback.position != last_position || !playback.is_playing || !self.is_ready {
                embedding.progress = (playback.position, Instant::now());
            } else if changed_at.elapsed() >= STALL_TIME
                && (duration == 0. || playback.position < duration - 0.5)
                && !embedding.has_stalled
            {
                embedding.has_stalled = true;
                has_stalled = true;
            }
        }
        if has_stalled {
            cx.emit(VideoEvent::Stalled);
        }
        if has_failed {
            cx.emit(VideoEvent::Failed);
        }
        cx.notify();
    }

    pub fn play(&mut self, cx: &mut Context<Self>) {
        match &mut self.restored {
            Some(restored) => restored.is_playing = true,
            None => self.start(),
        }
        self.show_controls(cx);
        cx.notify();
    }

    pub fn pause(&mut self, cx: &mut Context<Self>) {
        if let Some(restored) = &mut self.restored {
            restored.is_playing = false;
        }
        if let Ok(player) = &self.player {
            unsafe { player.player.pause() };
        }
        self.show_controls(cx);
        cx.notify();
    }

    pub fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        let Ok(player) = &self.player else {
            return;
        };
        if self.playback().is_playing {
            self.pause(cx);
        } else {
            let duration = player.duration();
            if duration > 0. && player.position() >= duration - 0.05 {
                player.seek(0.);
            }
            self.play(cx);
        }
    }

    fn toggle_muted(&mut self, cx: &mut Context<Self>) {
        self.is_muted = !self.is_muted;
        if let Some(restored) = &mut self.restored {
            restored.is_muted = self.is_muted;
        }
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
        if self.scrubbing.take() == Some(true) {
            self.start();
        }
        self.show_controls(cx);
        cx.notify();
    }

    fn render_controls(
        &self,
        is_playing: bool,
        position: f64,
        duration: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let actions = self
            .embedding
            .as_ref()
            .map(|embedding| (embedding.render_actions)(window, cx));
        let progress = if duration > 0. {
            (position / duration).clamp(0., 1.) as f32
        } else {
            0.
        };
        let colors = cx.theme().colors();
        let bounds = self.seek_bar_bounds.clone();
        let is_embedded = self.embedding.is_some();
        let is_full_screen = self
            .embedding
            .as_ref()
            .is_some_and(|embedding| embedding.full_screen.is_some());
        // The picture can be behind them, so the colors of the theme don't fit.
        let (icon_color, text_color, bar_color) = if is_full_screen {
            let white = Color::Custom(gpui::white());
            (white, white, gpui::white().opacity(0.3))
        } else {
            (Color::Default, Color::Muted, colors.element_background)
        };
        let time = move |text: String| Label::new(text).size(LabelSize::Small).color(text_color);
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
                .icon_color(icon_color)
                .map(|this| match (is_embedded, is_playing) {
                    (true, true) => this.tooltip(Tooltip::text("Pause (Space)")),
                    (true, false) => this.tooltip(Tooltip::text("Play (Space)")),
                    (false, _) => this.tooltip(Tooltip::for_action_title(
                        if is_playing { "Pause" } else { "Play" },
                        &TogglePlayback,
                    )),
                })
                .on_click(cx.listener(|this, _, _, cx| this.toggle_playback(cx))),
            )
            .when(is_embedded, |this| this.child(time(format_time(position))))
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
                        div().w_full().h_1().rounded_full().bg(bar_color).child(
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
            .child(time(if is_embedded {
                format_time(duration)
            } else {
                format!("{} / {}", format_time(position), format_time(duration))
            }))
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
                .icon_color(icon_color)
                .tooltip(Tooltip::text(if self.is_muted { "Unmute" } else { "Mute" }))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_muted(cx))),
            )
            .children(actions)
    }
}

impl EventEmitter<VideoEvent> for VideoView {}

impl Render for VideoView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let failure = match &self.player {
            Err(error) => Some(error.clone()),
            Ok(player) if player.status() == AVPlayerItemStatus::Failed => Some(player.error()),
            Ok(_) => None,
        };
        if let Some(error) = failure {
            return match &self.abs_path {
                Some(abs_path) => {
                    render_error("Could not play this video", error, abs_path.clone())
                }
                None => gpui::Empty.into_any_element(),
            };
        }
        let Ok(player) = &self.player else {
            return gpui::Empty.into_any_element();
        };
        if !self.is_ready && player.status() == AVPlayerItemStatus::ReadyToPlay {
            self.is_ready = true;
            if player.apply_rotation() {
                self.rotation_settles_at = Some(Instant::now() + ROTATION_SETTLE_TIME);
            }
            self.apply_restored();
        }
        let Ok(player) = &self.player else {
            return gpui::Empty.into_any_element();
        };
        if let Some(frame) = player.take_new_frame() {
            self.frame = Some(frame);
            self.awaits_frame = !self.is_ready;
        }
        let is_settling = self
            .rotation_settles_at
            .is_some_and(|settles_at| Instant::now() < settles_at);
        let is_playing = self.playback().is_playing;
        if is_playing || self.awaits_frame || is_settling {
            if self.embedding.is_some() {
                self.check_for_frame(cx);
            } else {
                window.request_animation_frame();
            }
        }
        let position = self.playback().position;
        let duration = self.player.as_ref().map_or(0., Player::duration);
        let is_embedded = self.embedding.is_some();
        let controls = self.render_controls(is_playing, position, duration, window, cx);
        let picture = div()
            .id("video-frame")
            .w_full()
            .when(!is_embedded, |this| this.p_4())
            .when(is_embedded, |this| this.bg(gpui::black()))
            .when(is_embedded && self.frame.is_none(), |this| {
                this.flex().items_center().justify_center().child(
                    Icon::new(IconName::LoadCircle)
                        .color(Color::Muted)
                        .with_rotate_animation(2),
                )
            })
            .when_some(self.frame.clone(), |this, frame| {
                this.child(surface(frame).object_fit(ObjectFit::Contain).size_full())
            })
            .on_click(cx.listener(|this, event, _, cx| this.clicked(event, cx)));
        let full_screen = self
            .embedding
            .as_ref()
            .and_then(|embedding| embedding.full_screen.as_ref());

        v_flex()
            .relative()
            .size_full()
            .on_mouse_move(cx.listener(|this, event, _, cx| this.mouse_moved(event, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.scrubbing.is_some() {
                        this.stop_scrubbing(cx);
                    }
                }),
            )
            .map(|this| match full_screen {
                None => this.child(picture.flex_1().min_h_0()).child(controls),
                Some(full_screen) => {
                    let are_shown = full_screen.are_shown;
                    let dark: Hsla = gpui::black().opacity(0.75);
                    let clear: Hsla = gpui::black().opacity(0.);
                    let fade = move |id: &'static str, element: Div| {
                        element.absolute().left_0().w_full().with_animation(
                            (id, full_screen.change),
                            Animation::new(CONTROLS_FADE_TIME),
                            move |element, delta| {
                                element.opacity(if are_shown { delta } else { 1. - delta })
                            },
                        )
                    };
                    this.child(picture.h_full())
                        .child(fade(
                            "video-title",
                            div().top_0().p_6().bg(shade(dark, clear)).child(
                                Label::new(full_screen.title.clone())
                                    .color(Color::Custom(gpui::white())),
                            ),
                        ))
                        .child(fade(
                            "video-controls",
                            div()
                                .bottom_0()
                                .p_4()
                                .pt_12()
                                .bg(shade(clear, dark))
                                .child(controls),
                        ))
                }
            })
            .into_any_element()
    }
}

/// Keeps white text readable on a picture. The colors go from the top to the bottom.
fn shade(top: Hsla, bottom: Hsla) -> gpui::Background {
    linear_gradient(
        180.,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 1.),
    )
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
    fn test_only_encrypted_addresses_are_played() {
        for address in ["http://example.com/secret", "file:///secret", ""] {
            let error = Player::from_url(address, Path::new("clip.mp4"))
                .err()
                .expect("this should not be played");
            assert!(!error.to_string().contains("secret"));
        }
    }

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

    #[test]
    fn test_every_playable_video_has_a_content_type() {
        for name in ["a.mp4", "a.MOV", "a.m4v", "a.webm", "a.png", "a"] {
            let name = Path::new(name);
            assert_eq!(
                content_type(name).is_some(),
                crate::can_play_video(name),
                "{name:?}"
            );
        }
    }
}
