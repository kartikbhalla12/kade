use crate::{AgentThreadStatus, CommonAnimationExt, prelude::*};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatStatus {
    NeedsAnswer,
    Failed,
    /// The user has not looked at the result yet.
    Finished,
    Working,
    Unconfirmed,
}

impl ChatStatus {
    pub fn new(status: AgentThreadStatus, is_unread: bool) -> Option<Self> {
        match status {
            AgentThreadStatus::WaitingForConfirmation => Some(Self::NeedsAnswer),
            AgentThreadStatus::Error => Some(Self::Failed),
            AgentThreadStatus::Running => Some(Self::Working),
            AgentThreadStatus::Unconfirmed => Some(Self::Unconfirmed),
            AgentThreadStatus::Completed => is_unread.then_some(Self::Finished),
        }
    }
}

/// Shows what a chat is doing, or how many chats of a project are doing it.
#[derive(IntoElement)]
pub struct ChatStatusBadge {
    status: ChatStatus,
    count: Option<usize>,
}

impl ChatStatusBadge {
    pub fn new(status: ChatStatus) -> Self {
        Self {
            status,
            count: None,
        }
    }

    pub fn count(mut self, count: usize) -> Self {
        self.count = Some(count);
        self
    }
}

impl RenderOnce for ChatStatusBadge {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let (icon, color) = match self.status {
            ChatStatus::NeedsAnswer => (IconName::Exclamation, cx.theme().status().warning),
            ChatStatus::Failed => (IconName::Close, cx.theme().status().error),
            ChatStatus::Finished => (IconName::Check, cx.theme().status().success),
            ChatStatus::Working => (IconName::LoadCircle, cx.theme().colors().terminal_ansi_blue),
            ChatStatus::Unconfirmed => (IconName::Info, cx.theme().colors().text_muted),
        };
        let icon = Icon::new(icon)
            .size(if self.count.is_some() {
                IconSize::XSmall
            } else {
                IconSize::Small
            })
            .color(Color::Custom(color));
        let size = rems_from_px(18_f32);
        h_flex()
            .flex_none()
            .h(size)
            .justify_center()
            .rounded_full()
            .bg(color.opacity(0.18))
            .child(if self.status == ChatStatus::Working {
                icon.with_rotate_animation(2).into_any_element()
            } else {
                icon.into_any_element()
            })
            .map(|this| match self.count {
                Some(count) => this.px_1p5().gap_0p5().child(
                    Label::new(count.to_string())
                        .size(LabelSize::XSmall)
                        .weight(gpui::FontWeight::SEMIBOLD)
                        .color(Color::Custom(color)),
                ),
                None => this.w(size),
            })
    }
}
