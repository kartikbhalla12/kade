//! A tab with one image or video of an issue.

use crate::{
    attachment_media::{
        AttachmentImage, AttachmentVideo, AttachmentVideoEvent, full_screen_button, large_image,
    },
    client::Attachment,
    full_screen::{FullScreen, FullScreenHost, MediaKey, full_screen_layer},
    issue_view::muted,
};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, Render,
    SharedString, Subscription, WeakEntity, Window,
};
use ui::prelude::*;
use util::{ResultExt as _, truncate_and_trailoff};
use workspace::{Item, Workspace, item::ItemEvent};

#[derive(Clone)]
pub(crate) enum MediaContent {
    Image(Entity<AttachmentImage>),
    Video(Entity<AttachmentVideo>),
}

impl MediaContent {
    fn attachment<'a>(&self, cx: &'a App) -> &'a Attachment {
        match self {
            Self::Image(image) => &image.read(cx).attachment,
            Self::Video(video) => &video.read(cx).attachment,
        }
    }
}

pub struct MediaTab {
    site: SharedString,
    content: MediaContent,
    full_screen: Option<FullScreen>,
    focus_handle: FocusHandle,
    _subscriptions: [Subscription; 2],
}

impl MediaTab {
    /// Activates the tab of this attachment when there is one. Deferred, because
    /// this hides the tab that the attachment is opened from.
    pub(crate) fn open(
        site: SharedString,
        content: MediaContent,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    let id = content.attachment(cx).id.clone();
                    let existing = workspace.items_of_type::<Self>(cx).find(|tab| {
                        let tab = tab.read(cx);
                        tab.site == site && tab.content.attachment(cx).id == id
                    });
                    if let Some(tab) = existing {
                        workspace.activate_item(&tab, true, true, window, cx);
                        return;
                    }
                    let tab = cx.new(|cx| Self::new(site, content, window, cx));
                    workspace.add_item_to_active_pane(Box::new(tab), None, true, window, cx);
                })
                .log_err();
        });
    }

    fn new(
        site: SharedString,
        content: MediaContent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let content_subscription = match &content {
            MediaContent::Image(image) => cx.observe(image, |_, _, cx| cx.notify()),
            MediaContent::Video(video) => {
                video.update(cx, |video, cx| video.move_to_tab(cx));
                cx.subscribe_in(video, window, |this, _, event, window, cx| match event {
                    AttachmentVideoEvent::Failed => this.leave_full_screen(window, cx),
                    AttachmentVideoEvent::ToggleFullScreen => this.toggle_full_screen(window, cx),
                    AttachmentVideoEvent::OpenInTab | AttachmentVideoEvent::Close => {}
                })
            }
        };
        let release_subscription = cx.on_release(|this, cx| {
            if let Some(full_screen) = this.full_screen.take() {
                full_screen.restore_later(cx);
            }
        });
        Self {
            site,
            content,
            full_screen: None,
            focus_handle: cx.focus_handle(),
            _subscriptions: [content_subscription, release_subscription],
        }
    }

    fn toggle_full_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.full_screen.is_some() {
            self.leave_full_screen(window, cx);
            return;
        }
        let has_failed = match &self.content {
            MediaContent::Image(image) => image.read(cx).has_failed(),
            MediaContent::Video(video) => video.read(cx).has_failed(),
        };
        if !has_failed {
            self.enter_full_screen(window, cx);
        }
    }

    fn key_pressed(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match MediaKey::from_event(event) {
            Some(MediaKey::ToggleFullScreen) => self.toggle_full_screen(window, cx),
            Some(MediaKey::TogglePlayback) => match &self.content {
                MediaContent::Video(video) => {
                    video.update(cx, |video, cx| video.toggle_playback(cx))
                }
                MediaContent::Image(_) => return,
            },
            Some(MediaKey::Move(_)) | None => return,
        }
        cx.stop_propagation();
    }

    fn render_image(&self, image: &Entity<AttachmentImage>, cx: &mut Context<Self>) -> AnyElement {
        let is_full_screen = self.full_screen.is_some();
        let image = image.read(cx);
        let view = cx.weak_entity();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .justify_center()
                    .when(!is_full_screen, |this| this.p_3())
                    .children(image.message().map(muted))
                    .children(image.image().map(|image| {
                        large_image(image, move |window, cx| {
                            view.update(cx, |this, cx| this.toggle_full_screen(window, cx))
                                .ok();
                        })
                    })),
            )
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .justify_center()
                    .p_3()
                    .gap_3()
                    .child(
                        muted(image.attachment.name.clone()).when(is_full_screen, |this| {
                            this.color(Color::Custom(gpui::white()))
                        }),
                    )
                    .when(!image.has_failed(), |this| {
                        this.child(
                            full_screen_button("image-full-screen", is_full_screen).on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.toggle_full_screen(window, cx)
                                }),
                            ),
                        )
                    }),
            )
            .into_any_element()
    }
}

impl FullScreenHost for MediaTab {
    fn full_screen_mut(&mut self) -> &mut Option<FullScreen> {
        &mut self.full_screen
    }

    fn full_screen_changed(&mut self, is_full_screen: bool, cx: &mut Context<Self>) {
        if let MediaContent::Video(video) = &self.content {
            video.update(cx, |video, cx| video.set_full_screen(is_full_screen, cx));
        }
    }
}

impl EventEmitter<()> for MediaTab {}

impl Focusable for MediaTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for MediaTab {
    type Event = ();

    fn to_item_events(_: &Self::Event, _: &mut dyn FnMut(ItemEvent)) {}

    fn tab_content_text(&self, _: usize, cx: &App) -> SharedString {
        truncate_and_trailoff(&self.content.attachment(cx).name, 40).into()
    }

    fn tab_tooltip_text(&self, cx: &App) -> Option<SharedString> {
        Some(self.content.attachment(cx).name.clone())
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(match self.content {
            MediaContent::Image(_) => IconName::Image,
            MediaContent::Video(_) => IconName::PlayFilled,
        }))
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn deactivated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_full_screen(window, cx);
        if let MediaContent::Video(video) = &self.content {
            video.update(cx, |video, cx| video.pause(cx));
        }
    }
}

impl Render for MediaTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.content.clone() {
            MediaContent::Image(image) => self.render_image(&image, cx),
            MediaContent::Video(video) => video.into_any_element(),
        };
        div()
            .key_context("JiraMedia")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                if this.full_screen.is_some() {
                    this.leave_full_screen(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_key_down(cx.listener(Self::key_pressed))
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .child(if self.full_screen.is_some() {
                full_screen_layer(content, window)
            } else {
                content
            })
    }
}

#[cfg(test)]
impl MediaTab {
    pub fn shows_video(&self, expected: &Entity<AttachmentVideo>) -> bool {
        matches!(&self.content, MediaContent::Video(video) if video == expected)
    }
}
