use super::*;
use acp_thread::UserMessage;
use feature_flags::{AcpBetaFeatureFlag, FeatureFlagAppExt as _};
use theme_settings::ThemeSettings;

/// Longer lines fill the bubble's maximum width anyway, so they aren't measured.
const MAX_MEASURED_CHARACTERS: usize = 160;
const MAX_PREVIEW_CHARACTERS: usize = 120;

/// Where a new chat branches off.
struct ForkPoint {
    /// Without a cursor, the agent forks at the end of the chat.
    cursor_id: Option<acp_v2::CursorId>,
}

impl ForkPoint {
    /// Forks after the reply to the message at `message_ix`. `None` when the agent can't fork
    /// there.
    fn after_reply_to(thread: &AcpThread, message_ix: usize, cx: &App) -> Option<Self> {
        if !cx.has_flag::<AcpBetaFeatureFlag>()
            || thread.parent_session_id().is_some()
            || !thread.connection().supports_fork_session()
        {
            return None;
        }
        let next_message_ix = thread
            .entries()
            .iter()
            .enumerate()
            .skip(message_ix + 1)
            .find_map(|(entry_ix, entry)| {
                matches!(entry, AgentThreadEntry::UserMessage(_)).then_some(entry_ix)
            });
        match next_message_ix {
            Some(next_message_ix) => {
                thread
                    .fork_cursor_before(next_message_ix)
                    .map(|cursor_id| Self {
                        cursor_id: Some(cursor_id),
                    })
            }
            None => (thread.status() != ThreadStatus::Generating).then(|| Self {
                cursor_id: thread.fork_cursor_at_end(),
            }),
        }
    }
}

/// The first line of a prompt, with mentions reduced to their names.
fn prompt_preview(prompt: &str) -> String {
    let Some(mut rest) = prompt.lines().map(str::trim).find(|line| !line.is_empty()) else {
        return "Attachment".to_string();
    };
    let mut preview = String::new();
    while let Some((before, link)) = rest.split_once('[') {
        preview.push_str(before);
        let parts = link.split_once("](").and_then(|(name, target)| {
            let (_, after) = target.split_once(')')?;
            (!name.contains('[')).then_some((name, after))
        });
        match parts {
            Some((name, after)) => {
                preview.push_str(name);
                rest = after;
            }
            None => {
                preview.push('[');
                rest = link;
            }
        }
    }
    preview.push_str(rest);
    match preview.char_indices().nth(MAX_PREVIEW_CHARACTERS) {
        Some((end, _)) => format!("{}…", preview.get(..end).unwrap_or(&preview)),
        None => preview,
    }
}

fn message_text_style(cx: &App) -> (TextStyle, Pixels) {
    let settings = ThemeSettings::get_global(cx);
    let text_style = TextStyle {
        font_family: settings.ui_font.family.clone(),
        font_fallbacks: settings.ui_font.fallbacks.clone(),
        font_features: settings.ui_font.features.clone(),
        font_weight: settings.ui_font.weight,
        ..Default::default()
    };
    (text_style, settings.agent_message_font_size(cx))
}

/// The space that an editor without a gutter keeps free around its text.
struct EditorInsets {
    left: Pixels,
    right: Pixels,
}

impl EditorInsets {
    fn new(window: &Window, cx: &App) -> Self {
        let (text_style, font_size) = message_text_style(cx);
        let text_system = window.text_system();
        let font_id = text_system.resolve_font(&text_style.font());
        let em_width = text_system
            .em_width(font_id, font_size)
            .unwrap_or_else(|_| text_system.em_layout_width(font_id, font_size));
        Self {
            left: -text_system.descent(font_id, font_size),
            right: em_width * 2.,
        }
    }
}

/// The width of a message's text, or `None` if the bubble should be as wide as it can be. An
/// editor always fills its container, so the bubble can't get its width from the editor.
fn message_text_width(message: &UserMessage, window: &Window, cx: &App) -> Option<Pixels> {
    let [acp_v2::ContentBlock::Text(text)] = message.content.source_blocks() else {
        return None;
    };
    // Mentions are drawn as chips, which have another width than their source.
    if text.text.contains("](") || text.text.contains('\t') {
        return None;
    }
    let (text_style, font_size) = message_text_style(cx);
    let mut width = px(0.);
    for line in text.text.lines() {
        if line.chars().nth(MAX_MEASURED_CHARACTERS).is_some() {
            return None;
        }
        let shaped = window.text_system().shape_line(
            line.to_string().into(),
            font_size,
            &[text_style.to_run(line.len())],
            None,
        );
        width = width.max(shaped.width);
    }
    Some(width)
}

impl ThreadView {
    pub(super) fn render_user_message(
        &self,
        entry_ix: usize,
        message: &UserMessage,
        editor: Entity<MessageEditor>,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let is_subagent = self.is_subagent();
        let thread = self.thread.read(cx);
        let rewind_target = thread.edit_target(entry_ix, cx);
        let can_edit = rewind_target.is_some();
        let is_editing = can_edit && self.editing_message == Some(entry_ix);
        // There is nothing to go back to before the first message, so agents can't replace it.
        let can_edit_in_new_chat = !can_edit
            && !is_subagent
            && message.can_edit_content()
            && thread.connection().supports_fork_session()
            && !thread
                .entries()
                .iter()
                .take(entry_ix)
                .any(|entry| matches!(entry, AgentThreadEntry::UserMessage(_)));
        let can_fork = ForkPoint::after_reply_to(thread, entry_ix, cx).is_some();
        let group = SharedString::from(format!("user-message-{entry_ix}"));
        let colors = cx.theme().colors();

        let padding = rems(0.75);
        let insets = EditorInsets::new(window, cx);
        let width = (!is_editing && !is_subagent)
            .then(|| message_text_width(message, window, cx))
            .flatten()
            .map(|width| {
                let borders_and_rounding = px(3.);
                width
                    + (insets.left + padding.to_pixels(window.rem_size())) * 2.
                    + borders_and_rounding
            });

        let bubble = div()
            .debug_selector(move || format!("user-message-bubble-{entry_ix}"))
            .map(|this| match width {
                Some(width) => this.w(width),
                None => this.w_full(),
            })
            .when(!is_subagent, |this| this.max_w(relative(0.85)))
            .px(padding)
            .py_2()
            .rounded_xl()
            .border_1()
            .border_color(if is_editing {
                colors.border_focused
            } else {
                colors.border.opacity(0.)
            })
            .bg(colors.element_background)
            .text_xs()
            .child(
                // The space at the end of the editor's lines would add to the padding, so it
                // hangs out of the bubble. What remains matches the left side.
                div()
                    .debug_selector(move || format!("user-message-editor-{entry_ix}"))
                    .mr(insets.left - insets.right)
                    .child(editor.clone()),
            );

        v_flex()
            .id(("user_message", entry_ix))
            .group(group.clone())
            .w_full()
            .pt_2()
            .pb_1()
            .px_5()
            .gap_1()
            .items_end()
            .child(bubble)
            .child(match rewind_target.filter(|_| is_editing) {
                Some(rewind_target) => self
                    .render_message_editing_controls(entry_ix, &rewind_target, editor, cx)
                    .into_any_element(),
                None => self
                    .render_message_actions(
                        entry_ix,
                        editor,
                        can_edit,
                        can_edit_in_new_chat,
                        can_fork,
                        cx,
                    )
                    .visible_on_hover(group)
                    .into_any_element(),
            })
            .into_any_element()
    }

    fn render_message_actions(
        &self,
        entry_ix: usize,
        editor: Entity<MessageEditor>,
        can_edit: bool,
        can_edit_in_new_chat: bool,
        can_fork: bool,
        cx: &Context<Self>,
    ) -> Div {
        let button = |id: &'static str, label: &'static str, icon: IconName| {
            Button::new((id, entry_ix), label)
                .style(ButtonStyle::Filled)
                .label_size(LabelSize::Small)
                .start_icon(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
        };
        h_flex()
            .gap_1()
            .justify_end()
            .when(can_edit, |this| {
                this.child(
                    button("edit-message", "Edit", IconName::Pencil).on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.editing_message = Some(entry_ix);
                            editor.focus_handle(cx).focus(window, cx);
                            cx.notify();
                        },
                    )),
                )
            })
            .when(can_edit_in_new_chat, |this| {
                let thread = self.thread.clone();
                let workspace = self.workspace.clone();
                this.child(
                    button("edit-message-in-new-chat", "Edit", IconName::Pencil)
                        .tooltip(Tooltip::text(
                            "The first message can't be replaced, so this opens it in a new chat",
                        ))
                        // Not a listener: opening the new chat reads this view.
                        .on_click(move |_, window, cx| {
                            let blocks = thread
                                .read(cx)
                                .entries()
                                .get(entry_ix)
                                .and_then(|entry| entry.user_message())
                                .map(|message| message.content.source_blocks().to_vec());
                            let panel = workspace
                                .upgrade()
                                .and_then(|workspace| workspace.read(cx).panel::<AgentPanel>(cx));
                            if let Some((blocks, panel)) = blocks.zip(panel) {
                                panel.update(cx, |panel, cx| {
                                    panel.edit_in_new_chat(blocks, window, cx);
                                });
                            }
                        }),
                )
            })
            .child(button("copy-message", "Copy", IconName::Copy).on_click({
                let thread = self.thread.clone();
                move |_, _, cx| {
                    let text = thread
                        .read(cx)
                        .entries()
                        .get(entry_ix)
                        .and_then(|entry| entry.user_message())
                        .map(|message| message.content.to_markdown(cx));
                    if let Some(text) = text {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                }
            }))
            .when(can_fork, |this| {
                let thread = self.thread.clone();
                let workspace = self.workspace.clone();
                this.child(
                    button("fork-message", "Fork", IconName::GitBranch)
                        .tooltip(Tooltip::text(
                            "Start a new chat that continues from the reply to this message",
                        ))
                        // Not a listener: opening the fork reads this view.
                        .on_click(move |_, window, cx| {
                            let Some(panel) = workspace
                                .upgrade()
                                .and_then(|workspace| workspace.read(cx).panel::<AgentPanel>(cx))
                            else {
                                return;
                            };
                            let Some(fork_point) =
                                ForkPoint::after_reply_to(thread.read(cx), entry_ix, cx)
                            else {
                                return;
                            };
                            panel.update(cx, |panel, cx| {
                                panel.fork_thread_at(
                                    thread.clone(),
                                    fork_point.cursor_id,
                                    window,
                                    cx,
                                );
                            });
                        }),
                )
            })
    }

    fn render_message_editing_controls(
        &self,
        entry_ix: usize,
        rewind_target: &RewindTarget,
        editor: Entity<MessageEditor>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let consequence = match rewind_target {
            RewindTarget::Cursor(_) => "Replaces the replies below. Your files stay as they are.",
            RewindTarget::Native(_) => "Editing will restart the thread from this point.",
        };
        h_flex()
            .w_full()
            .max_w(relative(0.85))
            .gap_2()
            .justify_between()
            .child(
                div().min_w_0().flex_1().child(
                    Label::new(consequence)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_1()
                    .child(
                        Button::new(("cancel-editing", entry_ix), "Cancel")
                            .style(ButtonStyle::Filled)
                            .label_size(LabelSize::Small)
                            .disabled(self.is_loading_contents)
                            .on_click(cx.listener(Self::cancel_editing)),
                    )
                    .child(
                        Button::new(("send-edited-message", entry_ix), "Send")
                            .style(ButtonStyle::Tinted(TintColor::Accent))
                            .label_size(LabelSize::Small)
                            .loading(self.is_loading_contents)
                            .disabled(self.is_loading_contents)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.regenerate(entry_ix, editor.clone(), window, cx);
                            })),
                    ),
            )
    }

    /// A button that lists the user's messages in this chat and scrolls to the chosen one.
    /// `None` while there is nothing to list.
    pub(crate) fn render_prompts_menu(
        thread_view: &Entity<Self>,
        cx: &App,
    ) -> Option<impl IntoElement + use<>> {
        let has_prompts = thread_view
            .read(cx)
            .thread
            .read(cx)
            .entries()
            .iter()
            .any(|entry| matches!(entry, AgentThreadEntry::UserMessage(_)));
        if !has_prompts {
            return None;
        }
        let thread_view = thread_view.downgrade();
        Some(
            PopoverMenu::new("prompts-menu")
                .trigger_with_tooltip(
                    Button::new("prompts-menu-button", "Prompts")
                        .label_size(LabelSize::Small)
                        .color(Color::Muted)
                        .start_icon(
                            Icon::new(IconName::ListTree)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        ),
                    Tooltip::text("Jump to One of Your Messages"),
                )
                .anchor(gpui::Anchor::TopRight)
                .menu(move |window, cx| {
                    let prompts = thread_view.upgrade()?.read(cx).prompts(cx);
                    let thread_view = thread_view.clone();
                    Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                        menu = menu.header("Your prompts in this chat");
                        for (prompt_ix, (entry_ix, preview)) in prompts.into_iter().enumerate() {
                            let thread_view = thread_view.clone();
                            menu = menu.custom_entry(
                                move |_, _| render_prompt_row(prompt_ix + 1, preview.clone()),
                                move |_, cx| {
                                    thread_view
                                        .update(cx, |this, cx| {
                                            this.scroll_to_user_message_index(Some(entry_ix), cx);
                                        })
                                        .log_err();
                                },
                            );
                        }
                        menu
                    }))
                }),
        )
    }

    fn prompts(&self, cx: &App) -> Vec<(usize, SharedString)> {
        self.thread
            .read(cx)
            .entries()
            .iter()
            .enumerate()
            .filter_map(|(entry_ix, entry)| {
                let message = entry.user_message()?;
                let preview = prompt_preview(&message.content.to_markdown(cx));
                Some((entry_ix, preview.into()))
            })
            .collect()
    }
}

fn render_prompt_row(number: usize, preview: SharedString) -> AnyElement {
    h_flex()
        .w_80()
        .gap_2()
        .child(Label::new(number.to_string()).color(Color::Muted))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Label::new(preview).truncate()),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_prompt_preview() {
        assert_eq!(
            prompt_preview("\n  Fix it, and add tests\nThanks"),
            "Fix it, and add tests"
        );
        assert_eq!(
            prompt_preview("Look at [@login.ts](file:///login.ts) and [@tests](file:///tests)."),
            "Look at @login.ts and @tests."
        );
        assert_eq!(
            prompt_preview("Why is items[0] empty [sic]?"),
            "Why is items[0] empty [sic]?"
        );
        assert_eq!(prompt_preview(" \n "), "Attachment");
        assert_eq!(
            prompt_preview(&"é".repeat(MAX_PREVIEW_CHARACTERS + 1)),
            format!("{}…", "é".repeat(MAX_PREVIEW_CHARACTERS))
        );
        assert_eq!(
            prompt_preview(&"é".repeat(MAX_PREVIEW_CHARACTERS)),
            "é".repeat(MAX_PREVIEW_CHARACTERS)
        );
    }
}
