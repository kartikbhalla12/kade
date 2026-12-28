use super::*;

impl ThreadView {
    pub(super) fn render_agent_update(
        &self,
        has_messages: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let version = self.new_server_version_available.as_ref()?;
        if has_messages && !self.can_restart_agent(cx) {
            return None;
        }

        let reports_claude_code_versions = self.project.upgrade().is_some_and(|project| {
            project
                .read(cx)
                .agent_server_store()
                .read(cx)
                .reports_claude_code_versions(&self.agent_id)
        });
        let (title, button_label): (SharedString, SharedString) = if reports_claude_code_versions {
            (
                format!("Claude {version} is ready, with new models").into(),
                "Update, keep this chat".into(),
            )
        } else if version.is_empty() {
            ("Agent Update Available".into(), "Reconnect".into())
        } else {
            (
                "New Version Available".into(),
                format!("Update to v{version}").into(),
            )
        };

        let server_view = self.server_view.clone();
        let max_content_width = AgentSettings::get_global(cx).max_content_width;
        Some(
            h_flex().w_full().px_2().pb_2().justify_center().child(
                h_flex()
                    .when_some(max_content_width, |this, width| this.flex_basis(width))
                    .when(max_content_width.is_none(), |this| this.w_full())
                    .flex_shrink_1()
                    .flex_grow_0()
                    .max_w_full()
                    .py_1()
                    .pl_2()
                    .pr_1()
                    .gap_2()
                    .rounded_md()
                    .bg(cx.theme().colors().element_background)
                    .child(
                        Icon::new(IconName::RotateCw)
                            .color(Color::Accent)
                            .size(IconSize::Small),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(title).size(LabelSize::Small).truncate()),
                    )
                    .child(
                        Button::new("update-button", button_label)
                            .label_size(LabelSize::Small)
                            .style(ButtonStyle::Filled)
                            .on_click(move |_, window, cx| {
                                server_view
                                    .update(cx, |view, cx| view.update_agent(window, cx))
                                    .log_err();
                            }),
                    ),
            ),
        )
    }

    /// Restarting ends the old agent process, and with it anything it still runs in the
    /// background.
    pub(super) fn can_restart_agent(&self, cx: &App) -> bool {
        let thread = self.thread.read(cx);
        thread.status() == ThreadStatus::Idle
            && !thread.has_unsettled_submissions()
            && thread
                .background_work()
                .is_none_or(|background_work| background_work.is_empty())
    }
}

impl ConversationView {
    /// Reopens the chat on a new connection, keeping input that was not sent yet.
    fn update_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.root_thread_view() else {
            self.reset(window, cx);
            return;
        };
        let view = view.read(cx);
        let input = view.snapshot_input(cx);
        let has_history = view.history_unavailable
            || view
                .thread
                .read(cx)
                .entries()
                .iter()
                .any(|entry| !matches!(entry, AgentThreadEntry::SessionMessage(_)));
        let work_dirs = input.work_dirs.clone();
        self.recovery = (!input.is_empty()).then_some(input);

        if has_history {
            self.reset(window, cx);
        } else {
            // Agents only store a session once it has a prompt, so an empty one can't be loaded.
            self.restart_session(None, None, work_dirs, None, window, cx);
        }
    }
}
