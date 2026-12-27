//! One image or video of an issue. It can move between the issue, the whole screen
//! and a tab of its own without being loaded again.

use crate::{
    client::{Attachment, AttachmentKind, JiraClient, TemporaryFile},
    issue_media::download_with_progress,
};
use anyhow::Context as _;
use futures::StreamExt as _;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EventEmitter, ImageDecodeLimits, ImageSource,
    ObjectFit, Render, RenderImage, SharedString, Subscription, Task, WeakEntity, Window, img,
};
use media_viewer::{Playback, VideoEvent, VideoView, can_play_audio, can_play_video};
use pull_requests::comment_ui::open_web_url;
use std::{path::Path, sync::Arc};
use ui::{Tooltip, prelude::*};

/// Larger ones would take up too much memory.
const MAX_SHOWN_IMAGE_SIZE: u64 = 50 * 1024 * 1024;

pub(crate) enum ImageState {
    Loading { percent: u32, _task: Task<()> },
    Ready(Arc<RenderImage>),
    Failed(SharedString),
}

pub(crate) struct AttachmentImage {
    pub attachment: Attachment,
    pub state: ImageState,
}

impl AttachmentImage {
    pub fn new(client: JiraClient, attachment: Attachment, cx: &mut Context<Self>) -> Self {
        // Images stay in the memory of the graphics card until they are dropped there.
        cx.on_release(|this, cx| {
            if let ImageState::Ready(image) = &this.state {
                cx.drop_image(image.clone(), None);
            }
        })
        .detach();
        if attachment.size > MAX_SHOWN_IMAGE_SIZE {
            return Self {
                attachment,
                state: ImageState::Failed("This image is too large to show it here".into()),
            };
        }
        let decoder = cx.image_decoder().clone();
        let (request, mut progress) = download_with_progress(
            attachment.size,
            {
                let attachment = attachment.clone();
                move |on_progress| async move {
                    let bytes = client.read(&attachment, on_progress).await?;
                    decoder
                        .decode(&bytes, None, ImageDecodeLimits::default())
                        .ok()
                        .flatten()
                        .context("This image format can't be shown here")
                }
            },
            cx,
        );
        let task = cx.spawn(async move |this, cx| {
            while let Some(new_percent) = progress.next().await {
                this.update(cx, |this, cx| {
                    if let ImageState::Loading { percent, .. } = &mut this.state {
                        *percent = new_percent;
                        cx.notify();
                    }
                })
                .ok();
            }
            let result = request.await;
            this.update(cx, |this, cx| {
                this.state = match result {
                    Ok(image) => ImageState::Ready(Arc::new(image)),
                    Err(error) => ImageState::Failed(format!("{error:#}").into()),
                };
                cx.notify();
            })
            .ok();
        });
        Self {
            attachment,
            state: ImageState::Loading {
                percent: 0,
                _task: task,
            },
        }
    }

    pub fn has_failed(&self) -> bool {
        matches!(self.state, ImageState::Failed(_))
    }

    /// What to say while there is no image.
    pub fn message(&self) -> Option<SharedString> {
        match &self.state {
            ImageState::Loading { percent, .. } => Some(format!("Loading… {percent}%").into()),
            ImageState::Ready(_) => None,
            ImageState::Failed(error) => Some(error.clone()),
        }
    }

    pub fn image(&self) -> Option<Arc<RenderImage>> {
        match &self.state {
            ImageState::Ready(image) => Some(image.clone()),
            _ => None,
        }
    }
}

/// Fits into its parent.
pub(crate) fn large_image(
    image: Arc<RenderImage>,
    on_double_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    // The number restarts animations.
    let id = ("full-image", image.id.0);
    img(ImageSource::Render(image))
        .id(id)
        .max_w_full()
        .max_h_full()
        .object_fit(ObjectFit::Contain)
        .on_click(move |event: &ClickEvent, window, cx| {
            // A click next to the image closes it.
            cx.stop_propagation();
            if event.click_count() == 2 {
                on_double_click(window, cx);
            }
        })
        .into_any_element()
}

pub(crate) fn full_screen_button(id: &'static str, is_full_screen: bool) -> IconButton {
    let (icon, tooltip) = if is_full_screen {
        (IconName::Minimize, "Leave Full Screen (F or Escape)")
    } else {
        (IconName::Maximize, "Full Screen (F)")
    };
    IconButton::new(id, icon)
        .icon_size(IconSize::Small)
        .when(is_full_screen, |this| {
            this.icon_color(Color::Custom(gpui::white()))
        })
        .tooltip(Tooltip::text(tooltip))
}

pub(crate) enum AttachmentVideoEvent {
    /// It can't be played.
    Failed,
    ToggleFullScreen,
    OpenInTab,
    Close,
}

enum VideoState {
    /// With the percentage, if the whole file has to be loaded first.
    Loading {
        percent: Option<u32>,
        _task: Task<()>,
    },
    Ready {
        video: Entity<VideoView>,
        /// Deleted once the video is closed.
        _file: Option<TemporaryFile>,
        _subscription: Subscription,
    },
    Failed(SharedString),
}

pub(crate) struct AttachmentVideo {
    client: JiraClient,
    pub attachment: Attachment,
    issue_url: String,
    state: VideoState,
    /// Where to go on once the video is loaded.
    playback: Playback,
    /// Addresses expire, so another one is asked for, but only once.
    has_new_address: bool,
    is_in_tab: bool,
    is_full_screen: bool,
}

impl EventEmitter<AttachmentVideoEvent> for AttachmentVideo {}

impl AttachmentVideo {
    pub fn new(
        client: JiraClient,
        attachment: Attachment,
        issue_url: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            client,
            attachment,
            issue_url,
            state: VideoState::Failed("Kade can't play this video format".into()),
            playback: Playback {
                is_playing: true,
                ..Playback::default()
            },
            has_new_address: false,
            is_in_tab: false,
            is_full_screen: false,
        };
        let name = this.attachment.name.clone();
        let name = Path::new(name.as_ref());
        if can_play_video(name) || can_play_audio(name) {
            this.stream(cx);
        }
        this
    }

    pub fn has_failed(&self) -> bool {
        matches!(self.state, VideoState::Failed(_))
    }

    pub fn download_percent(&self) -> Option<u32> {
        match self.state {
            VideoState::Loading { percent, .. } => percent,
            _ => None,
        }
    }

    fn stream(&mut self, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let attachment = self.attachment.clone();
        let request = cx.background_spawn(async move { client.streaming_url(&attachment).await });
        self.state = VideoState::Loading {
            percent: None,
            _task: cx.spawn(async move |this, cx| {
                let result = request.await;
                this.update(cx, |this, cx| match result {
                    Ok(url) => {
                        let name = this.attachment.name.clone();
                        let actions = Self::actions(cx.weak_entity());
                        let video = cx.new(|cx| {
                            VideoView::from_url(url.expose(), Path::new(name.as_ref()), actions, cx)
                        });
                        this.show(video, None, cx);
                    }
                    Err(error) => {
                        log::info!("Could not stream a Jira attachment: {error:#}");
                        this.download(cx);
                    }
                })
                .ok();
            }),
        };
        cx.notify();
    }

    /// Loads the whole file, for videos that can't be played from where they are.
    fn download(&mut self, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let attachment = self.attachment.clone();
        let (request, mut progress) = download_with_progress(
            attachment.size,
            move |on_progress| async move { client.download(&attachment, on_progress).await },
            cx,
        );
        self.state = VideoState::Loading {
            percent: Some(0),
            _task: cx.spawn(async move |this, cx| {
                while let Some(new_percent) = progress.next().await {
                    this.update(cx, |this, cx| {
                        if let VideoState::Loading { percent, .. } = &mut this.state {
                            *percent = Some(new_percent);
                            cx.notify();
                        }
                    })
                    .ok();
                }
                let result = request.await;
                this.update(cx, |this, cx| match result {
                    Ok(file) => {
                        let actions = Self::actions(cx.weak_entity());
                        let video = cx.new(|cx| VideoView::from_path(file.path(), actions, cx));
                        this.show(video, Some(file), cx);
                    }
                    Err(error) => this.fail(format!("{error:#}"), cx),
                })
                .ok();
            }),
        };
        cx.notify();
    }

    fn show(
        &mut self,
        video: Entity<VideoView>,
        file: Option<TemporaryFile>,
        cx: &mut Context<Self>,
    ) {
        let is_streaming = file.is_none();
        let subscription = cx.subscribe(&video, move |this, video, event, cx| match event {
            VideoEvent::DoubleClicked => cx.emit(AttachmentVideoEvent::ToggleFullScreen),
            VideoEvent::Failed if is_streaming => {
                let (playback, was_ready) =
                    video.read_with(cx, |video, _| (video.playback(), video.was_ready()));
                this.stream_failed(playback, was_ready, cx);
            }
            VideoEvent::Failed => this.fail("Kade can't play this video", cx),
            VideoEvent::Stalled if is_streaming && !this.has_new_address => {
                let playback = video.read_with(cx, |video, _| video.playback());
                this.stream_failed(playback, true, cx);
            }
            VideoEvent::Stalled => {}
        });
        let title = self.is_full_screen.then(|| self.attachment.name.clone());
        let playback = self.playback;
        video.update(cx, |video, cx| {
            video.set_full_screen(title, cx);
            video.restore(playback, cx);
        });
        self.state = VideoState::Ready {
            video,
            _file: file,
            _subscription: subscription,
        };
        cx.notify();
    }

    fn stream_failed(&mut self, playback: Playback, was_ready: bool, cx: &mut Context<Self>) {
        if !was_ready {
            self.download(cx);
            return;
        }
        self.playback = playback;
        if self.has_new_address {
            self.download(cx);
        } else {
            self.has_new_address = true;
            self.stream(cx);
        }
    }

    fn fail(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.state = VideoState::Failed(error.into());
        cx.emit(AttachmentVideoEvent::Failed);
        cx.notify();
    }

    /// Also keeps a video from starting that is still loading.
    pub fn pause(&mut self, cx: &mut Context<Self>) {
        self.playback.is_playing = false;
        if let VideoState::Ready { video, .. } = &self.state {
            video.update(cx, |video, cx| video.pause(cx));
        }
    }

    pub fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        if let VideoState::Ready { video, .. } = &self.state {
            video.update(cx, |video, cx| video.toggle_playback(cx));
        }
    }

    pub fn set_full_screen(&mut self, is_full_screen: bool, cx: &mut Context<Self>) {
        self.is_full_screen = is_full_screen;
        let title = is_full_screen.then(|| self.attachment.name.clone());
        if let VideoState::Ready { video, .. } = &self.state {
            video.update(cx, |video, cx| video.set_full_screen(title, cx));
        }
        cx.notify();
    }

    pub fn move_to_tab(&mut self, cx: &mut Context<Self>) {
        self.is_in_tab = true;
        cx.notify();
    }

    /// The buttons for the controls of the player.
    fn actions(this: WeakEntity<Self>) -> impl Fn(&mut Window, &mut App) -> AnyElement + 'static {
        move |_, cx| {
            this.update(cx, |this, cx| this.render_actions(cx).into_any_element())
                .unwrap_or_else(|_| gpui::Empty.into_any_element())
        }
    }

    fn render_actions(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        h_flex()
            .flex_none()
            .gap_1()
            .when(!self.is_in_tab && !self.is_full_screen, |this| {
                this.child(
                    IconButton::new("open-video-in-tab", IconName::ArrowUpRight)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text("Open in Tab"))
                        .on_click(
                            cx.listener(|_, _, _, cx| cx.emit(AttachmentVideoEvent::OpenInTab)),
                        ),
                )
            })
            // There is nothing to see in full screen.
            .when(self.attachment.kind() != AttachmentKind::Audio, |this| {
                this.child(
                    full_screen_button("video-full-screen", self.is_full_screen).on_click(
                        cx.listener(|_, _, _, cx| cx.emit(AttachmentVideoEvent::ToggleFullScreen)),
                    ),
                )
            })
            .when(!self.is_in_tab && !self.is_full_screen, |this| {
                this.child(
                    IconButton::new("close-video", IconName::Close)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text("Close (Escape)"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(AttachmentVideoEvent::Close))),
                )
            })
    }
}

impl Render for AttachmentVideo {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let message: SharedString = match &self.state {
            VideoState::Ready { video, .. } => {
                return div().size_full().child(video.clone()).into_any_element();
            }
            VideoState::Loading { percent: None, .. } => "Loading…".into(),
            VideoState::Loading {
                percent: Some(percent),
                ..
            } => format!("Downloading… {percent}%").into(),
            VideoState::Failed(error) => error.clone(),
        };
        let text_color = if self.is_full_screen {
            Color::Custom(gpui::white())
        } else {
            Color::Muted
        };
        let name = Label::new(self.attachment.name.clone())
            .size(LabelSize::Small)
            .when(self.is_full_screen, |this| this.color(text_color));
        let message = Label::new(message).size(LabelSize::Small).color(text_color);
        let url = self.issue_url.clone();
        let open_in_jira = Button::new("open-video-in-jira", "Open in Jira")
            .style(ButtonStyle::Outlined)
            .label_size(LabelSize::Small)
            .on_click(move |_, _, cx| open_web_url(&url, cx));
        if self.has_failed() && !self.is_in_tab {
            return h_flex()
                .w_full()
                .flex_wrap()
                .px_3()
                .py_1p5()
                .gap_2()
                .child(name)
                .child(message)
                .child(div().flex_1())
                .child(open_in_jira)
                .child(
                    IconButton::new("close-video", IconName::Close)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text("Close (Escape)"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(AttachmentVideoEvent::Close))),
                )
                .into_any_element();
        }
        v_flex()
            .size_full()
            .p_4()
            .gap_2()
            .items_center()
            .justify_center()
            .child(name)
            .child(message)
            .map(|this| {
                if self.has_failed() {
                    this.child(open_in_jira)
                } else {
                    this.child(self.render_actions(cx))
                }
            })
            .into_any_element()
    }
}

#[cfg(test)]
impl AttachmentVideo {
    pub fn is_loading(&self) -> bool {
        matches!(self.state, VideoState::Loading { .. })
    }
}
