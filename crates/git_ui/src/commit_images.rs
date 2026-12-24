//! The photos that a commit changed, shown below their file's header.

use crate::commit_view::CommitView;
use editor::display_map::{BlockContext, BlockPlacement, BlockProperties, BlockStyle};
use gpui::{AnyElement, App, Image, ObjectFit, SharedString, WeakEntity, img};
use language::BufferId;
use std::sync::Arc;
use ui::prelude::*;

/// In lines of the editor, so that the commit scrolls in even steps.
const HEIGHT_IN_LINES: u32 = 16;

#[derive(Clone, Debug)]
pub(crate) enum CommitImage {
    /// The commit added or deleted the photo, so there is none on this side.
    Missing,
    Loading,
    Loaded(Arc<Image>),
    Failed(SharedString),
}

impl CommitImage {
    pub fn load(content: Option<Vec<u8>>) -> Self {
        let Some(content) = content else {
            return Self::Failed("Git no longer has this version".into());
        };
        match project::image_store::create_gpui_image(content) {
            Ok(image) => Self::Loaded(image),
            Err(error) => {
                log::error!("could not show an image of a commit: {error:#}");
                Self::Failed("This image can't be shown".into())
            }
        }
    }

    fn render(&self) -> Option<AnyElement> {
        let message = |text: SharedString| {
            Label::new(text)
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element()
        };
        Some(match self {
            Self::Missing => return None,
            Self::Loading => message("Loading…".into()),
            Self::Failed(error) => message(error.clone()),
            Self::Loaded(image) => img(image.clone())
                .size_full()
                .object_fit(ObjectFit::ScaleDown)
                .into_any_element(),
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CommitImages {
    pub before: CommitImage,
    pub after: CommitImage,
}

impl CommitImages {
    pub fn loading(is_created: bool, is_deleted: bool) -> Self {
        let side = |is_missing| {
            if is_missing {
                CommitImage::Missing
            } else {
                CommitImage::Loading
            }
        };
        Self {
            before: side(is_created),
            after: side(is_deleted),
        }
    }

    fn render(&self, cx: &App) -> impl IntoElement + use<> {
        let is_changed = !matches!(self.before, CommitImage::Missing)
            && !matches!(self.after, CommitImage::Missing);
        let side = |label: &'static str, image: &CommitImage| {
            Some(
                v_flex()
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    // A single photo is new or deleted, which the header already says.
                    .when(is_changed, |this| {
                        this.child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
                    })
                    .child(
                        h_flex()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .justify_center()
                            .overflow_hidden()
                            .rounded_md()
                            .border_1()
                            .border_color(cx.theme().colors().border_variant)
                            .bg(cx.theme().colors().editor_background)
                            .child(image.render()?),
                    ),
            )
        };
        h_flex()
            .size_full()
            .gap_3()
            .children(side("Before", &self.before))
            .children(side("After", &self.after))
    }
}

pub(crate) fn image_block<P>(
    position: P,
    buffer_id: BufferId,
    commit_view: WeakEntity<CommitView>,
) -> BlockProperties<P> {
    BlockProperties {
        placement: BlockPlacement::Below(position),
        height: Some(HEIGHT_IN_LINES),
        style: BlockStyle::Flex,
        render: Arc::new(move |cx: &mut BlockContext| {
            let images = commit_view
                .upgrade()
                .and_then(|commit_view| commit_view.read(cx.app).images(buffer_id).cloned());
            div()
                .w_full()
                .h(cx.line_height * HEIGHT_IN_LINES as f32)
                .pl(cx.anchor_x)
                .pr_4()
                .py_2()
                .children(images.map(|images| images.render(cx.app)))
                .into_any_element()
        }),
        priority: 0,
    }
}
