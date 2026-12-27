use crate::{pdf::PdfView, video::VideoView};
use anyhow::{Context as _, Result};
use file_icons::FileIcons;
use gpui::{
    AnyElement, App, Context, Entity, EntityId, EventEmitter, FocusHandle, Focusable, IntoElement,
    Render, SharedString, Task, Window,
};
use project::{Project, ProjectEntryId, ProjectPath};
use settings::Settings as _;
use std::{path::Path, sync::Arc};
use ui::prelude::*;
use util::paths::PathExt as _;
use workspace::{
    ItemSettings, Pane,
    invalid_item_view::InvalidItemView,
    item::{Item, ItemBufferKind, ItemEvent, ProjectItem},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MediaKind {
    Pdf,
    Video,
    Audio,
}

impl MediaKind {
    pub(crate) fn for_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_lowercase().as_str() {
            "pdf" => Some(Self::Pdf),
            "mp4" | "m4v" | "mov" => Some(Self::Video),
            "mp3" | "wav" | "m4a" | "aac" | "flac" => Some(Self::Audio),
            _ => None,
        }
    }
}

pub struct MediaItem {
    kind: MediaKind,
    abs_path: Arc<Path>,
    project_path: ProjectPath,
    entry_id: Option<ProjectEntryId>,
}

impl project::ProjectItem for MediaItem {
    fn try_open(
        project: &Entity<Project>,
        path: &ProjectPath,
        cx: &mut App,
    ) -> Option<Task<Result<Entity<Self>>>> {
        let project_state = project.read(cx);
        // The system's decoders read the file themselves, so it has to be here.
        if !project_state.is_local() {
            return None;
        }
        let abs_path = project_state.absolute_path(path, cx)?;
        let kind = MediaKind::for_path(&abs_path)?;
        let project_path = path.clone();
        let project = project.clone();
        Some(cx.spawn(async move |cx| {
            let metadata = cx.background_spawn({
                let abs_path = abs_path.clone();
                async move { std::fs::metadata(abs_path) }
            });
            metadata.await.context("the file could not be read")?;
            Ok(cx.new(|cx| Self {
                kind,
                abs_path: abs_path.into(),
                entry_id: project
                    .read(cx)
                    .entry_for_path(&project_path, cx)
                    .map(|entry| entry.id),
                project_path,
            }))
        }))
    }

    fn entry_id(&self, _: &App) -> Option<ProjectEntryId> {
        self.entry_id
    }

    fn project_path(&self, _: &App) -> Option<ProjectPath> {
        Some(self.project_path.clone())
    }

    fn is_dirty(&self) -> bool {
        false
    }
}

#[derive(Clone)]
enum Content {
    Pdf(Entity<PdfView>),
    Video(Entity<VideoView>),
}

pub struct MediaView {
    item: Entity<MediaItem>,
    content: Content,
    focus_handle: FocusHandle,
}

impl MediaView {
    fn new(item: Entity<MediaItem>, cx: &mut Context<Self>) -> Self {
        let (kind, abs_path) = {
            let item = item.read(cx);
            (item.kind, item.abs_path.clone())
        };
        let focus_handle = cx.focus_handle();
        let content = match kind {
            MediaKind::Pdf => Content::Pdf(cx.new(|cx| PdfView::new(abs_path, cx))),
            MediaKind::Video | MediaKind::Audio => {
                Content::Video(cx.new(|cx| VideoView::new(abs_path, cx)))
            }
        };
        Self {
            item,
            content,
            focus_handle,
        }
    }
}

impl EventEmitter<()> for MediaView {}

impl Focusable for MediaView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for MediaView {
    type Event = ();

    fn to_item_events(_: &Self::Event, _: &mut dyn FnMut(ItemEvent)) {}

    fn for_each_project_item(
        &self,
        cx: &App,
        f: &mut dyn FnMut(EntityId, &dyn project::ProjectItem),
    ) {
        f(self.item.entity_id(), self.item.read(cx))
    }

    fn tab_content_text(&self, _: usize, cx: &App) -> SharedString {
        self.item
            .read(cx)
            .abs_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into()
    }

    fn tab_tooltip_text(&self, cx: &App) -> Option<SharedString> {
        let path = self.item.read(cx).abs_path.compact();
        Some(path.to_string_lossy().into_owned().into())
    }

    fn tab_icon(&self, _: &Window, cx: &App) -> Option<Icon> {
        ItemSettings::get_global(cx)
            .file_icons
            .then(|| FileIcons::get_icon(&self.item.read(cx).abs_path, cx))
            .flatten()
            .map(Icon::from_path)
    }

    fn buffer_kind(&self, _: &App) -> ItemBufferKind {
        ItemBufferKind::Singleton
    }

    fn deactivated(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        // Sound should not go on from a tab that is no longer visible.
        if let Content::Video(video) = &self.content {
            video.update(cx, |video, cx| video.pause(cx));
        }
    }
}

impl ProjectItem for MediaView {
    type Item = MediaItem;

    fn for_project_item(
        _: Entity<Project>,
        _: Option<&Pane>,
        item: Entity<Self::Item>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(item, cx)
    }

    fn for_broken_project_item(
        abs_path: &Path,
        is_local: bool,
        error: &anyhow::Error,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<InvalidItemView> {
        Some(InvalidItemView::new(abs_path, is_local, error, window, cx))
    }
}

impl Render for MediaView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .map(|this| match &self.content {
                Content::Pdf(pdf) => {
                    let (zoom_in, zoom_out, reset) = (pdf.clone(), pdf.clone(), pdf.clone());
                    this.key_context("PdfViewer")
                        .on_action(move |_: &crate::pdf::ZoomIn, _, cx| {
                            zoom_in.update(cx, |pdf, cx| pdf.zoom_in(cx))
                        })
                        .on_action(move |_: &crate::pdf::ZoomOut, _, cx| {
                            zoom_out.update(cx, |pdf, cx| pdf.zoom_out(cx))
                        })
                        .on_action(move |_: &crate::pdf::ResetZoom, _, cx| {
                            reset.update(cx, |pdf, cx| pdf.reset_zoom(cx))
                        })
                        .child(pdf.clone())
                }
                Content::Video(video) => {
                    let toggle = video.clone();
                    this.key_context("VideoPlayer")
                        .on_action(move |_: &crate::video::TogglePlayback, _, cx| {
                            toggle.update(cx, |video, cx| video.toggle_playback(cx))
                        })
                        .child(video.clone())
                }
            })
    }
}

pub(crate) fn render_error(
    title: &'static str,
    error: SharedString,
    abs_path: Arc<Path>,
) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .child(Label::new(title))
        .child(Label::new(error).size(LabelSize::Small).color(Color::Muted))
        .child(
            Button::new("open-with-system", "Open in Default App")
                .style(ButtonStyle::Outlined)
                .on_click(move |_, _, cx| cx.open_with_system(&abs_path)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_kind_comes_from_the_extension() {
        let kind = |path: &str| MediaKind::for_path(Path::new(path));
        assert_eq!(kind("a/report.PDF"), Some(MediaKind::Pdf));
        assert_eq!(kind("Screen Recording.mov"), Some(MediaKind::Video));
        assert_eq!(kind("clip.mp4"), Some(MediaKind::Video));
        // The system cannot decode these, so they keep the default app button.
        assert_eq!(kind("clip.mkv"), None);
        assert_eq!(kind("Interview.MP3"), Some(MediaKind::Audio));
        assert_eq!(kind("beep.wav"), Some(MediaKind::Audio));
        assert_eq!(kind("voice.ogg"), None);
        assert_eq!(kind("pdf"), None);
    }
}
