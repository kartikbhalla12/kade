use super::*;
use gpui::KeyUpEvent;

pub(crate) const STOP_CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(3);

/// The first of the two Escape presses needed to stop the agent.
pub(super) struct StopConfirmation {
    activity_generation: u64,
    /// Holding a key down repeats its action, so a second Escape only counts
    /// once the first one has been released.
    key_released: bool,
    _expiry: Task<()>,
}

impl ThreadView {
    fn is_agent_working(&self, cx: &App) -> bool {
        self.thread_retry_status.is_some() || self.thread.read(cx).status() != ThreadStatus::Idle
    }

    /// Ignores a press made during an earlier turn, so it can't help stop the next one.
    fn active_stop_confirmation(&self, cx: &App) -> Option<&StopConfirmation> {
        self.stop_confirmation.as_ref().filter(|confirmation| {
            self.is_agent_working(cx)
                && confirmation.activity_generation == self.thread.read(cx).activity_generation()
        })
    }

    pub(super) fn is_awaiting_stop_confirmation(&self, cx: &App) -> bool {
        self.active_stop_confirmation(cx).is_some()
    }

    pub(super) fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_thread_search(window, cx) {
            return;
        }
        if self.editing_message.is_some() {
            self.cancel_editing(&ClickEvent::default(), window, cx);
            return;
        }
        if !self.is_agent_working(cx) {
            self.cancel_generation(cx);
            return;
        }

        match self
            .active_stop_confirmation(cx)
            .map(|confirmation| confirmation.key_released)
        {
            Some(true) => self.cancel_generation(cx),
            Some(false) => {}
            None => self.request_stop_confirmation(cx),
        }
    }

    fn request_stop_confirmation(&mut self, cx: &mut Context<Self>) {
        let expiry = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(STOP_CONFIRMATION_TIMEOUT)
                .await;
            this.update(cx, |this, cx| {
                this.stop_confirmation = None;
                cx.notify();
            })
            .ok();
        });
        self.stop_confirmation = Some(StopConfirmation {
            activity_generation: self.thread.read(cx).activity_generation(),
            key_released: false,
            _expiry: expiry,
        });
        cx.notify();
    }

    pub(super) fn handle_stop_key_up(
        &mut self,
        event: &KeyUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        // Ctrl-C is bound to the same action as Escape. Other keys are ignored because
        // one typed just before Escape can be released after it.
        if matches!(event.keystroke.key.as_str(), "escape" | "c")
            && let Some(confirmation) = self.stop_confirmation.as_mut()
        {
            confirmation.key_released = true;
        }
    }

    pub(super) fn render_stop_confirmation(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.is_awaiting_stop_confirmation(cx) {
            return None;
        }

        let max_content_width = AgentSettings::get_global(cx).max_content_width;
        Some(
            h_flex()
                .w_full()
                .px_2()
                .py_1()
                .justify_center()
                .child(
                    h_flex()
                        .w_full()
                        .when_some(max_content_width, |this, max_width| this.max_w(max_width))
                        .px_2p5()
                        .py_1p5()
                        .gap_x_2()
                        .flex_wrap()
                        .justify_between()
                        .rounded_md()
                        .bg(cx.theme().status().warning_background)
                        .child(
                            Label::new(format!(
                                "Press Escape again to stop {}",
                                self.agent_display_name
                            ))
                            .size(LabelSize::Small)
                            .color(Color::Warning),
                        )
                        .child(
                            Label::new("Keeps working if you do nothing")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                )
                .into_any_element(),
        )
    }
}
