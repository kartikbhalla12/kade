use super::subagent_card::{SubagentCardState, SubagentStatus};
use super::*;
use acp_thread::SessionMessageSide;
use ui::Indicator;
use util::truncate_and_trailoff;

const MAX_COLLAPSED_ROWS: usize = 4;
const MAX_ACTIVITY_CHARS: usize = 160;

/// What a subagent is doing, in the terms the strip, the cards and the side view show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SubagentPhase {
    Running,
    NeedsYou,
    Done,
    Failed,
    Stopped,
    /// It stopped working without reporting how that went.
    Idle,
    Unknown,
}

impl SubagentPhase {
    pub(super) fn new(status: SubagentStatus, needs_you: bool) -> Self {
        if needs_you {
            return Self::NeedsYou;
        }
        match status {
            SubagentStatus::Running => Self::Running,
            SubagentStatus::Completed => Self::Done,
            SubagentStatus::Failed => Self::Failed,
            SubagentStatus::Canceled => Self::Stopped,
            SubagentStatus::Idle => Self::Idle,
            SubagentStatus::Unknown => Self::Unknown,
        }
    }

    pub(super) fn is_live(self) -> bool {
        matches!(self, Self::Running | Self::NeedsYou)
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::NeedsYou => "Needs you",
            Self::Done => "Done",
            Self::Failed => "Failed",
            Self::Stopped => "Stopped",
            Self::Idle => "Idle",
            Self::Unknown => "Status unknown",
        }
    }

    pub(super) fn dot(self) -> Indicator {
        Indicator::dot().color(match self {
            Self::Running => Color::Accent,
            Self::NeedsYou => Color::Warning,
            Self::Done => Color::Success,
            Self::Failed => Color::Error,
            Self::Stopped | Self::Idle | Self::Unknown => Color::Muted,
        })
    }

    fn sort_rank(self) -> usize {
        match self {
            Self::Running => 0,
            Self::NeedsYou => 1,
            Self::Done | Self::Failed | Self::Stopped | Self::Idle | Self::Unknown => 2,
        }
    }

    fn activity(
        self,
        attention: Option<SharedString>,
        latest: Option<String>,
        error: Option<SharedString>,
    ) -> SharedString {
        match self {
            Self::NeedsYou => attention.unwrap_or_else(|| self.label().into()),
            Self::Running => latest.map_or_else(|| "Starting…".into(), SharedString::from),
            Self::Failed => match error.and_then(|error| plain_line(error.lines())) {
                Some(error) => format!("Failed · {error}").into(),
                None => self.label().into(),
            },
            Self::Done | Self::Stopped | Self::Idle | Self::Unknown => self.label().into(),
        }
    }
}

/// Something a subagent waits for the user to answer.
pub(super) struct SubagentAttention {
    pub text: SharedString,
    /// The subagent's entry that shows the request, if the request belongs to one.
    pub entry_ix: Option<usize>,
}

impl SubagentAttention {
    pub(super) fn pending(
        conversation: &Conversation,
        thread: &AcpThread,
        cx: &App,
    ) -> Option<Self> {
        let session_id = thread.session_id();
        if let Some(request) = conversation.pending_permission_request_for_session(session_id, cx) {
            let subject = request
                .generic_request()
                .and_then(|request| request.subject.as_ref());
            let tool_call_id = request.legacy_tool_call_id().or(match subject {
                Some(acp_v2::RequestPermissionSubject::ToolCall(subject)) => {
                    Some(&subject.tool_call.tool_call_id)
                }
                _ => None,
            });
            let tool_call = tool_call_id.and_then(|id| thread.tool_call(id));
            let kind = match subject {
                Some(acp_v2::RequestPermissionSubject::Command(_)) => {
                    Some(&acp_v2::ToolKind::Execute)
                }
                _ => tool_call.map(|(_, tool_call)| tool_call.kind()),
            };
            return Some(Self {
                text: permission_text(kind).into(),
                entry_ix: tool_call.map(|(entry_ix, _)| entry_ix),
            });
        }

        let elicitation_id = conversation.elicitation_requests.get(session_id)?.first()?;
        Some(Self {
            text: "Needs an answer".into(),
            entry_ix: thread
                .elicitation(elicitation_id)
                .map(|(entry_ix, _)| entry_ix),
        })
    }
}

fn permission_text(kind: Option<&acp_v2::ToolKind>) -> &'static str {
    match kind {
        Some(acp_v2::ToolKind::Execute) => "Needs permission to run a command",
        Some(acp_v2::ToolKind::Edit) => "Needs permission to edit a file",
        Some(acp_v2::ToolKind::Delete) => "Needs permission to delete a file",
        Some(acp_v2::ToolKind::Move) => "Needs permission to move a file",
        Some(acp_v2::ToolKind::Read) => "Needs permission to read a file",
        Some(acp_v2::ToolKind::Fetch) => "Needs permission to open a web page",
        _ => "Needs permission",
    }
}

/// The current state of a whole subagent, read from its thread on every render.
pub(super) struct SubagentSummary {
    pub session_id: acp_v2::SessionId,
    pub title: SharedString,
    pub phase: SubagentPhase,
    pub activity: SharedString,
    pub elapsed: Option<Duration>,
    pub can_stop: bool,
    pub attention_entry_ix: Option<usize>,
}

impl SubagentSummary {
    pub(super) fn new(conversation: &Conversation, thread: &AcpThread, cx: &App) -> Self {
        let state = subagent_state(conversation, thread, cx);
        let attention = SubagentAttention::pending(conversation, thread, cx);
        let phase = SubagentPhase::new(state.status, attention.is_some());
        let latest = (phase == SubagentPhase::Running)
            .then(|| latest_activity(thread, cx))
            .flatten();
        let title = state.title(thread.title().filter(|title| !title.is_empty()));
        let can_stop = state.can_stop
            && thread
                .subagent_association()
                .is_none_or(|association| association.can_cancel);
        let attention_entry_ix = attention.as_ref().and_then(|attention| attention.entry_ix);
        Self {
            session_id: thread.session_id().clone(),
            title,
            phase,
            activity: phase.activity(
                attention.map(|attention| attention.text),
                latest,
                state.error,
            ),
            elapsed: thread.activity_duration(),
            can_stop,
            attention_entry_ix,
        }
    }
}

/// A subagent that reports its own state shows that. Otherwise its outcome is its parent's
/// latest tool call for it.
fn subagent_state(conversation: &Conversation, thread: &AcpThread, cx: &App) -> SubagentCardState {
    if thread.subagent_association().is_none() || !thread.has_received_session_state() {
        let tool_call = thread
            .parent_session_id()
            .and_then(|parent_session_id| conversation.thread(parent_session_id))
            .and_then(|parent| parent.read(cx).tool_call_for_subagent(thread.session_id()));
        if let Some(tool_call) = tool_call {
            return SubagentCardState::for_subagent_tool_call(tool_call, Some(thread), cx);
        }
    }
    SubagentCardState::from_acp_subagent(thread, None)
}

fn latest_activity(thread: &AcpThread, cx: &App) -> Option<String> {
    thread.entries().iter().rev().find_map(|entry| match entry {
        AgentThreadEntry::ToolCall(tool_call) => {
            plain_line(tool_call.label.read(cx).source().lines())
        }
        AgentThreadEntry::AssistantMessage(message) => match message.chunks.last()? {
            AssistantMessageChunk::Message { block, .. } => {
                plain_line(block.to_markdown(cx).lines().rev())
            }
            AssistantMessageChunk::Thought { .. } => Some("Thinking…".to_string()),
        },
        _ => None,
    })
}

/// The first of `lines` with any text, without its Markdown formatting.
fn plain_line<'a>(lines: impl Iterator<Item = &'a str>) -> Option<String> {
    lines
        .map(str::trim)
        .filter(|line| !line.starts_with("```"))
        .map(|line| {
            line.trim_start_matches('#')
                .replace("**", "")
                .replace('`', "")
                .trim()
                .to_string()
        })
        .find(|line| !line.is_empty())
        .map(|line| truncate_and_trailoff(&line, MAX_ACTIVITY_CHARS))
}

/// Whether a subagent has a row. A finished one keeps its row until the next message: it
/// was either given work since the last message, or has worked since the strip last cleared.
fn has_strip_row(
    phase: SubagentPhase,
    delegated_since_last_message: bool,
    activity_generation: u64,
    cleared_generation: Option<u64>,
) -> bool {
    phase.is_live()
        || delegated_since_last_message
        || activity_generation > cleared_generation.unwrap_or(0)
}

/// The rows to show while the strip is collapsed, in order. A subagent that waits for the
/// user is never hidden, whatever the limit.
fn collapsed_rows(phases: &[SubagentPhase]) -> Vec<usize> {
    let needs_you = phases
        .iter()
        .filter(|phase| **phase == SubagentPhase::NeedsYou)
        .count();
    let mut remaining = MAX_COLLAPSED_ROWS.saturating_sub(needs_you);
    phases
        .iter()
        .enumerate()
        .filter_map(|(ix, phase)| {
            if *phase == SubagentPhase::NeedsYou {
                return Some(ix);
            }
            remaining = remaining.checked_sub(1)?;
            Some(ix)
        })
        .collect()
}

fn push_descendants(thread: &AcpThread, descendants: &mut Vec<Entity<AcpThread>>, cx: &App) {
    for subagent in thread.subagents() {
        descendants.push(subagent.clone());
        push_descendants(subagent.read(cx), descendants, cx);
    }
}

/// What the strip can't read from the threads: the user's choices, and which finished
/// subagents an earlier message already cleared.
#[derive(Default)]
pub(super) struct SubagentStripState {
    is_expanded: bool,
    /// The activity generation at which each finished subagent was cleared, so that one
    /// which works again gets its row back.
    cleared_generations: HashMap<acp_v2::SessionId, u64>,
    elapsed_time_task: Option<Task<()>>,
}

impl ThreadView {
    /// Every subagent below this thread, in the order they were started.
    fn subagent_threads(&self, cx: &App) -> Vec<Entity<AcpThread>> {
        let conversation = self.conversation.read(cx);
        let mut subagents = Vec::new();
        push_descendants(self.thread.read(cx), &mut subagents, cx);

        // Permission requests are only reachable through the strip, so a subagent whose
        // parent does not own it must still be listed.
        let mut unowned = conversation
            .threads
            .values()
            .filter(|thread| {
                thread.read(cx).parent_session_id().is_some() && !subagents.contains(*thread)
            })
            .cloned()
            .collect::<Vec<_>>();
        unowned.sort_by(|a, b| a.read(cx).session_id().0.cmp(&b.read(cx).session_id().0));
        subagents.extend(unowned);
        subagents
    }

    fn sessions_delegated_to_since_last_message(&self, cx: &App) -> HashSet<acp_v2::SessionId> {
        let thread = self.thread.read(cx);
        thread
            .entries()
            .iter()
            .rev()
            .take_while(|entry| !matches!(entry, AgentThreadEntry::UserMessage(_)))
            .filter_map(|entry| match entry {
                AgentThreadEntry::ToolCall(tool_call) => tool_call
                    .subagent_session_info
                    .as_ref()
                    .map(|info| info.session_id.clone()),
                AgentThreadEntry::SessionMessage(message) => {
                    match message.side(thread.session_id()) {
                        SessionMessageSide::Outgoing { recipient } => recipient.cloned(),
                        _ => None,
                    }
                }
                _ => None,
            })
            .collect()
    }

    fn subagent_rows(&self, cx: &App) -> Vec<SubagentSummary> {
        let conversation = self.conversation.read(cx);
        let delegated_to = self.sessions_delegated_to_since_last_message(cx);
        let mut rows = self
            .subagent_threads(cx)
            .into_iter()
            .filter_map(|thread| {
                let thread = thread.read(cx);
                let summary = SubagentSummary::new(conversation, thread, cx);
                has_strip_row(
                    summary.phase,
                    delegated_to.contains(&summary.session_id),
                    thread.activity_generation(),
                    self.subagent_strip
                        .cleared_generations
                        .get(&summary.session_id)
                        .copied(),
                )
                .then_some(summary)
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| row.phase.sort_rank());
        rows
    }

    /// Drops the finished subagents from the strip. Their cards stay in the chat.
    pub(super) fn clear_finished_subagents(&mut self, cx: &mut Context<Self>) {
        let conversation = self.conversation.read(cx);
        let finished = self
            .subagent_threads(cx)
            .into_iter()
            .filter_map(|thread| {
                let thread = thread.read(cx);
                let summary = SubagentSummary::new(conversation, thread, cx);
                (!summary.phase.is_live())
                    .then(|| (summary.session_id, thread.activity_generation()))
            })
            .collect::<Vec<_>>();
        self.subagent_strip.cleared_generations.extend(finished);
        cx.notify();
    }

    pub(super) fn clear_finished_subagents_after_message(
        &mut self,
        entry_ix: usize,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.thread.read(cx).entries().get(entry_ix),
            Some(AgentThreadEntry::UserMessage(_))
        ) {
            self.clear_finished_subagents(cx);
        }
    }

    /// Redraws once a second while this view shows the elapsed time of live work. The turn
    /// timer already does so during this thread's own turn.
    pub(super) fn sync_subagent_elapsed_time(&mut self, is_live: bool, cx: &mut Context<Self>) {
        if !is_live || self.turn_fields._turn_timer_task.is_some() {
            self.subagent_strip.elapsed_time_task = None;
            return;
        }
        if self.subagent_strip.elapsed_time_task.is_some() {
            return;
        }
        self.subagent_strip.elapsed_time_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let is_live = this.update(cx, |this, cx| {
                    let is_live = this.shows_live_subagent(cx);
                    if !is_live {
                        // This view may not be on screen, where a render would do this.
                        this.subagent_strip.elapsed_time_task = None;
                    }
                    cx.notify();
                    is_live
                });
                if !matches!(is_live, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn shows_live_subagent(&self, cx: &App) -> bool {
        let conversation = self.conversation.read(cx);
        if self.parent_session_id.is_some() {
            return SubagentSummary::new(conversation, self.thread.read(cx), cx)
                .phase
                .is_live();
        }
        self.subagent_threads(cx).iter().any(|thread| {
            SubagentSummary::new(conversation, thread.read(cx), cx)
                .phase
                .is_live()
        })
    }

    /// Opens a subagent, at `entry_ix` if given.
    pub(super) fn open_subagent(
        &mut self,
        session_id: &acp_v2::SessionId,
        entry_ix: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server_view) = self.server_view.upgrade() else {
            return;
        };
        let subagent_view = server_view.update(cx, |server_view, cx| {
            server_view.navigate_to_thread(session_id.clone(), window, cx);
            server_view.thread_view(session_id)
        });
        if let Some(subagent_view) = subagent_view
            && let Some(entry_ix) = entry_ix
        {
            subagent_view.update(cx, |view, cx| view.scroll_to_entry(entry_ix, cx));
        }
    }

    pub(super) fn render_subagent_strip(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.parent_session_id.is_some() {
            return None;
        }
        let rows = self.subagent_rows(cx);
        self.sync_subagent_elapsed_time(rows.iter().any(|row| row.phase.is_live()), cx);
        if rows.is_empty() {
            self.subagent_strip.is_expanded = false;
            return None;
        }

        let total_rows = rows.len();
        let is_expanded = self.subagent_strip.is_expanded;
        let collapsed_rows =
            collapsed_rows(&rows.iter().map(|row| row.phase).collect::<Vec<_>>());
        let has_more = collapsed_rows.len() < total_rows;
        let open_session_id = self
            .server_view
            .upgrade()
            .and_then(|server_view| server_view.read(cx).subagent_beside().cloned());
        let visible_rows = rows
            .iter()
            .enumerate()
            .filter(|(ix, _)| is_expanded || collapsed_rows.contains(ix))
            .map(|(_, row)| {
                self.render_subagent_strip_row(
                    row,
                    open_session_id.as_ref() == Some(&row.session_id),
                    cx,
                )
            })
            .collect::<Vec<_>>();
        let max_content_width = AgentSettings::get_global(cx).max_content_width;

        Some(
            h_flex()
                .w_full()
                .px_2()
                .pb_2()
                .justify_center()
                .child(
                    v_flex()
                        .debug_selector(|| "subagent-strip".into())
                        .when_some(max_content_width, |this, max_w| this.flex_basis(max_w))
                        .when(max_content_width.is_none(), |this| this.w_full())
                        .flex_shrink_1()
                        .flex_grow_0()
                        .max_w_full()
                        .min_w_0()
                        .p_1()
                        .rounded_md()
                        .bg(cx.theme().colors().element_background)
                        .child(
                            v_flex()
                                .id("subagent-strip-rows")
                                .max_h(rems(16.))
                                .overflow_y_scroll()
                                .children(visible_rows),
                        )
                        .when(has_more, |this| {
                            this.child(
                                Button::new(
                                    "toggle-subagent-strip",
                                    if is_expanded {
                                        "Show fewer".to_string()
                                    } else {
                                        format!("Show all {total_rows}")
                                    },
                                )
                                .label_size(LabelSize::Small)
                                .color(Color::Muted)
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.subagent_strip.is_expanded =
                                            !this.subagent_strip.is_expanded;
                                        cx.notify();
                                    },
                                )),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_subagent_strip_row(
        &self,
        row: &SubagentSummary,
        is_open: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let session_id = row.session_id.clone();
        let colors = cx.theme().colors();
        let title = row.title.clone();
        let activity = row.activity.clone();
        let attention_entry_ix = row.attention_entry_ix;

        h_flex()
            .w_full()
            .min_w_0()
            .h_7()
            .flex_none()
            .pr_1()
            .gap_1()
            .rounded_md()
            .when(is_open, |this| this.bg(colors.ghost_element_selected))
            .hover(|style| style.bg(colors.ghost_element_hover))
            .child(
                h_flex()
                    .id(format!("subagent-strip-{session_id}"))
                    .debug_selector(|| format!("subagent-strip-{session_id}"))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .pl_2()
                    .gap_2()
                    .cursor_pointer()
                    .child(row.phase.dot())
                    .child(
                        div()
                            .flex_initial()
                            .min_w_0()
                            .child(Label::new(title.clone()).size(LabelSize::Small).truncate()),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(activity.clone())
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                    )
                    .when_some(row.elapsed, |this, elapsed| {
                        this.child(
                            div().flex_none().child(
                                Label::new(duration_alt_display(elapsed))
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                        )
                    })
                    .tooltip(move |_, cx| {
                        Tooltip::with_meta(title.clone(), None, activity.clone(), cx)
                    })
                    .on_click(cx.listener({
                        let session_id = session_id.clone();
                        move |this, _, window, cx| {
                            this.open_subagent(&session_id, None, window, cx);
                        }
                    })),
            )
            .when(row.phase == SubagentPhase::NeedsYou, |this| {
                this.child(
                    div()
                        .flex_none()
                        .debug_selector(|| format!("subagent-strip-review-{session_id}"))
                        .child(
                            Button::new(format!("review-subagent-{session_id}"), "Review")
                                .style(ButtonStyle::Filled)
                                .label_size(LabelSize::Small)
                                .on_click(cx.listener({
                                    let session_id = session_id.clone();
                                    move |this, _, window, cx| {
                                        this.open_subagent(
                                            &session_id,
                                            attention_entry_ix,
                                            window,
                                            cx,
                                        );
                                    }
                                })),
                        ),
                )
            })
            .when(row.can_stop, |this| {
                this.child(
                    div()
                        .flex_none()
                        .debug_selector(|| format!("subagent-strip-stop-{session_id}"))
                        .child(
                            IconButton::new(
                                format!("stop-strip-subagent-{session_id}"),
                                IconName::Stop,
                            )
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .tooltip(Tooltip::text("Stop Subagent"))
                            .on_click(cx.listener({
                                let session_id = session_id.clone();
                                move |this, _, _, cx| {
                                    let thread =
                                        this.conversation.read(cx).thread(&session_id).cloned();
                                    if let Some(thread) = thread {
                                        this.cancel_thread(&thread, cx).detach();
                                    }
                                }
                            })),
                        ),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phases_follow_the_status_unless_the_subagent_waits_for_the_user() {
        for (status, phase) in [
            (SubagentStatus::Running, SubagentPhase::Running),
            (SubagentStatus::Completed, SubagentPhase::Done),
            (SubagentStatus::Failed, SubagentPhase::Failed),
            (SubagentStatus::Canceled, SubagentPhase::Stopped),
            (SubagentStatus::Idle, SubagentPhase::Idle),
            (SubagentStatus::Unknown, SubagentPhase::Unknown),
        ] {
            assert_eq!(SubagentPhase::new(status, false), phase);
            assert_eq!(SubagentPhase::new(status, true), SubagentPhase::NeedsYou);
        }
    }

    #[test]
    fn each_phase_says_what_the_subagent_is_doing() {
        let activity = |phase: SubagentPhase, error: Option<&'static str>| {
            phase
                .activity(
                    Some("Needs permission to run a command".into()),
                    Some("Reading middleware.ts".to_string()),
                    error.map(SharedString::from),
                )
                .to_string()
        };
        assert_eq!(
            activity(SubagentPhase::Running, None),
            "Reading middleware.ts"
        );
        assert_eq!(
            activity(SubagentPhase::NeedsYou, None),
            "Needs permission to run a command"
        );
        assert_eq!(activity(SubagentPhase::Done, None), "Done");
        assert_eq!(activity(SubagentPhase::Stopped, None), "Stopped");
        assert_eq!(activity(SubagentPhase::Failed, None), "Failed");
        assert_eq!(
            activity(SubagentPhase::Failed, Some("Token limit\nDetails")),
            "Failed · Token limit"
        );
        assert_eq!(
            SubagentPhase::Running.activity(None, None, None).as_ref(),
            "Starting…"
        );
    }

    #[test]
    fn running_subagents_come_first_in_a_stable_order() {
        let mut rows = [
            ("done", SubagentPhase::Done),
            ("needs-you", SubagentPhase::NeedsYou),
            ("running-1", SubagentPhase::Running),
            ("failed", SubagentPhase::Failed),
            ("running-2", SubagentPhase::Running),
        ];
        rows.sort_by_key(|(_, phase)| phase.sort_rank());
        assert_eq!(
            rows.map(|(name, _)| name),
            ["running-1", "running-2", "needs-you", "done", "failed"]
        );
    }

    #[test]
    fn collapsing_never_hides_a_subagent_that_needs_the_user() {
        use SubagentPhase::{Done, NeedsYou, Running};

        assert_eq!(collapsed_rows(&[Running, Done]), vec![0, 1]);
        assert_eq!(
            collapsed_rows(&[Running, Running, Running, Running, Running, NeedsYou, Done]),
            vec![0, 1, 2, 5]
        );
        assert_eq!(collapsed_rows(&[NeedsYou; 6]), vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn finished_subagents_leave_the_strip_after_the_next_message() {
        let done = SubagentPhase::Done;
        assert!(has_strip_row(done, true, 1, None), "just finished");
        assert!(
            has_strip_row(done, false, 1, None),
            "started before the last message, and finished after it"
        );
        assert!(!has_strip_row(done, false, 1, Some(1)), "cleared");
        assert!(has_strip_row(done, false, 2, Some(1)), "worked again");
        assert!(
            has_strip_row(done, true, 0, Some(0)),
            "given new work by an agent that reports no state"
        );
        assert!(
            !has_strip_row(done, false, 0, None),
            "restored from an earlier session"
        );
        for live in [SubagentPhase::Running, SubagentPhase::NeedsYou] {
            assert!(has_strip_row(live, false, 1, Some(1)));
        }
    }

    #[test]
    fn activity_is_one_plain_line() {
        assert_eq!(
            plain_line("Read `src/middleware.ts`".lines()).as_deref(),
            Some("Read src/middleware.ts")
        );
        assert_eq!(
            plain_line("```\ncargo test\n```".lines()).as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            plain_line("## Found\n\nTwo **places**\n".lines().rev()).as_deref(),
            Some("Two places")
        );
        assert_eq!(plain_line("\n  \n".lines()), None);
    }

    #[test]
    fn permission_requests_name_what_they_are_for() {
        assert_eq!(
            permission_text(Some(&acp_v2::ToolKind::Execute)),
            "Needs permission to run a command"
        );
        assert_eq!(
            permission_text(Some(&acp_v2::ToolKind::Other)),
            "Needs permission"
        );
        assert_eq!(permission_text(None), "Needs permission");
    }
}
