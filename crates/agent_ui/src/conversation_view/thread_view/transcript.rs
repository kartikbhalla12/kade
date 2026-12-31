use super::entry_groups::{
    EntryDescription, EntryGroup, Step, StepKind, StepStatus, group_containing, group_entries,
    message_preview, plain_step_label, summarize_steps,
};
use super::*;
use gpui::EntityId;
use std::{collections::BTreeSet, ops::Range};

const VISIBLE_LIVE_STEPS: usize = 4;

/// Lets tests of individual entries see each one as it is drawn on its own.
#[cfg(test)]
pub(crate) struct ShowEveryEntry;

#[cfg(test)]
impl gpui::Global for ShowEveryEntry {}

struct TranscriptEntry {
    description: EntryDescription,
    /// Agents don't report times, so these are only known for entries that this view saw
    /// arrive and finish.
    started_at: Option<Instant>,
    ended_at: Option<Instant>,
}

/// How the thread's entries are folded, kept up to date by thread events so that drawing a row
/// doesn't look at the other entries.
pub(super) struct Transcript {
    /// A parent draws its subagents' entries through their views, with its own context. Those
    /// previews can start in the middle of a group, so they are never folded.
    view_id: EntityId,
    pub(super) shows_every_entry: bool,
    entries: Vec<TranscriptEntry>,
    groups: Vec<EntryGroup>,
    /// Every entry of the groups that the user opened. Remembering all of them keeps the
    /// entries open when their group grows, splits or merges.
    opened_entries: BTreeSet<usize>,
    /// The entry of the active search match, whose group is open until the search moves on.
    search_result: Option<usize>,
    pub(super) edit_stats: HashMap<acp_v2::ToolCallId, DiffStats>,
    /// Edits that were opened or left closed because of their size, which happens only once so
    /// that the user's own choice stays.
    pub(super) sized_edits: HashSet<acp_v2::ToolCallId>,
}

/// What a transcript can't work out again from the thread.
#[derive(Clone)]
pub(super) struct MovedTranscript {
    times: Vec<(Option<Instant>, Option<Instant>)>,
    opened_entries: BTreeSet<usize>,
    sized_edits: HashSet<acp_v2::ToolCallId>,
}

impl Transcript {
    pub(super) fn snapshot_for_move(&self) -> MovedTranscript {
        MovedTranscript {
            times: self
                .entries
                .iter()
                .map(|entry| (entry.started_at, entry.ended_at))
                .collect(),
            opened_entries: self.opened_entries.clone(),
            sized_edits: self.sized_edits.clone(),
        }
    }

    /// The entries have to be described again afterwards, because a command only counts as
    /// running in the background when its start is known.
    pub(super) fn restore_moved(&mut self, moved: MovedTranscript) {
        for (entry, (started_at, ended_at)) in self.entries.iter_mut().zip(moved.times) {
            entry.started_at = started_at;
            entry.ended_at = ended_at;
        }
        self.opened_entries = moved.opened_entries;
        self.sized_edits = moved.sized_edits;
    }

    pub(super) fn new(cx: &Context<ThreadView>) -> Self {
        Self {
            view_id: cx.entity_id(),
            #[cfg(test)]
            shows_every_entry: cx.has_global::<ShowEveryEntry>(),
            #[cfg(not(test))]
            shows_every_entry: false,
            entries: Vec::new(),
            groups: Vec::new(),
            opened_entries: BTreeSet::new(),
            search_result: None,
            edit_stats: HashMap::default(),
            sized_edits: HashSet::default(),
        }
    }

    /// Returns whether the groups may have changed.
    fn record(
        &mut self,
        entry_ix: usize,
        mut description: EntryDescription,
        is_generating: bool,
    ) -> bool {
        let now = Instant::now();
        let mut changed = false;
        if entry_ix == self.entries.len() {
            self.entries.push(TranscriptEntry {
                description: description.clone(),
                started_at: is_generating.then_some(now),
                ended_at: None,
            });
            changed = true;
        }
        let Some(entry) = self.entries.get_mut(entry_ix) else {
            return false;
        };
        if let EntryDescription::Step(step) = &mut description {
            // A chat that is loaded again may never learn how its old processes ended.
            if step.status == StepStatus::Background && entry.started_at.is_none() {
                step.status = StepStatus::Done;
            }
            if matches!(step.status, StepStatus::Running | StepStatus::Background) {
                entry.ended_at = None;
            } else if step.kind != StepKind::Thinking {
                entry.ended_at.get_or_insert(now);
            }
        }
        if entry.description != description {
            // The time that a command waited for approval isn't time that it ran.
            if entry.description == EntryDescription::Visible
                && entry.started_at.is_some()
                && matches!(
                    &description,
                    EntryDescription::Step(step) if step.status == StepStatus::Running
                )
            {
                entry.started_at = Some(now);
            }
            entry.description = description;
            changed = true;
        }
        changed
    }

    /// Thoughts have no status: they end when something follows them or the turn stops.
    fn finish_thinking(&mut self, entries: Range<usize>) {
        let now = Instant::now();
        let entries = entries.start..entries.end.min(self.entries.len());
        for entry in self.entries.get_mut(entries).into_iter().flatten() {
            if matches!(
                &entry.description,
                EntryDescription::Step(step) if step.kind == StepKind::Thinking
            ) {
                entry.ended_at.get_or_insert(now);
            }
        }
    }

    /// Returns the entries whose height may have changed.
    fn regroup(&mut self) -> Option<Range<usize>> {
        let groups = group_entries(self.entries.iter().map(|entry| &entry.description));
        let previous_groups = std::mem::replace(&mut self.groups, groups);
        let unchanged = previous_groups
            .iter()
            .zip(&self.groups)
            .take_while(|(previous, current)| previous == current)
            .count();
        let changed = previous_groups
            .iter()
            .skip(unchanged)
            .chain(self.groups.iter().skip(unchanged))
            .map(|group| group.range.clone())
            .reduce(|left, right| left.start.min(right.start)..left.end.max(right.end))?;
        let end = changed.end.min(self.entries.len());
        Some(changed.start.min(end)..end)
    }

    fn remove(&mut self, removed: Range<usize>) {
        let end = removed.end.min(self.entries.len());
        let removed = removed.start.min(end)..end;
        self.entries.drain(removed.clone());
        let reindex = |entry_ix: usize| {
            if entry_ix < removed.start {
                Some(entry_ix)
            } else if entry_ix < removed.end {
                None
            } else {
                Some(entry_ix - removed.len())
            }
        };
        self.opened_entries = self
            .opened_entries
            .iter()
            .filter_map(|entry_ix| reindex(*entry_ix))
            .collect();
        self.search_result = self.search_result.and_then(reindex);
    }

    fn is_open(&self, group: &EntryGroup) -> bool {
        self.opened_entries
            .range(group.range.clone())
            .next()
            .is_some()
            || self
                .search_result
                .is_some_and(|entry_ix| group.range.contains(&entry_ix))
    }

    fn set_open(&mut self, group: &EntryGroup, is_open: bool) {
        for entry_ix in group.range.clone() {
            if is_open {
                self.opened_entries.insert(entry_ix);
            } else {
                self.opened_entries.remove(&entry_ix);
            }
        }
        if !is_open
            && self
                .search_result
                .is_some_and(|entry_ix| group.range.contains(&entry_ix))
        {
            self.search_result = None;
        }
    }

    fn steps(&self, group: &EntryGroup) -> impl Iterator<Item = (usize, &TranscriptEntry, &Step)> {
        let start = group.range.start;
        self.entries
            .get(group.range.clone())
            .unwrap_or_default()
            .iter()
            .enumerate()
            .filter_map(move |(offset, entry)| match &entry.description {
                EntryDescription::Step(step) => Some((start + offset, entry, step)),
                EntryDescription::Blank | EntryDescription::Visible => None,
            })
    }

    /// `None` unless the whole group was seen from start to end.
    fn duration(&self, group: &EntryGroup) -> Option<Duration> {
        let mut started_at: Option<Instant> = None;
        let mut ended_at: Option<Instant> = None;
        for (_, entry, _) in self.steps(group) {
            let entry_start = entry.started_at?;
            let entry_end = entry.ended_at?;
            started_at = Some(started_at.map_or(entry_start, |start| start.min(entry_start)));
            ended_at = Some(ended_at.map_or(entry_end, |end| end.max(entry_end)));
        }
        Some(ended_at?.saturating_duration_since(started_at?))
    }
}

impl ThreadView {
    pub(crate) fn has_background_steps(&self) -> bool {
        self.transcript.entries.iter().any(|entry| {
            matches!(
                &entry.description,
                EntryDescription::Step(step) if step.status == StepStatus::Background
            )
        })
    }

    pub(super) fn rebuild_transcript(&mut self, cx: &mut Context<Self>) {
        let entries = 0..self.thread.read(cx).entries().len();
        self.sync_transcript_entries(entries, cx);
    }

    pub(super) fn update_transcript(&mut self, event: &AcpThreadEvent, cx: &mut Context<Self>) {
        let count = self.thread.read(cx).entries().len();
        match event {
            AcpThreadEvent::NewEntry => {
                let known = self.transcript.entries.len();
                // The entry before a new one may have gained text without an event of its own.
                let previous = known.saturating_sub(1);
                self.sync_transcript_entries(previous..count, cx);
                self.transcript
                    .finish_thinking(previous..count.saturating_sub(1));
            }
            AcpThreadEvent::EntryUpdated(entry_ix) => {
                if let Some(AgentThreadEntry::ToolCall(tool_call)) =
                    self.thread.read(cx).entries().get(*entry_ix)
                {
                    self.transcript.edit_stats.remove(&tool_call.id);
                }
                self.sync_transcript_entries(*entry_ix..entry_ix + 1, cx);
            }
            AcpThreadEvent::EntriesRemoved(range) => {
                self.transcript.remove(range.clone());
                self.sync_transcript_entries(0..count, cx);
            }
            AcpThreadEvent::ToolAuthorizationRequested(_)
            | AcpThreadEvent::ToolAuthorizationReceived(_)
            | AcpThreadEvent::ElicitationRequested(_)
            | AcpThreadEvent::ElicitationResponded(_) => {
                self.sync_transcript_entries(0..count, cx);
            }
            AcpThreadEvent::StatusChanged
            | AcpThreadEvent::Stopped { .. }
            | AcpThreadEvent::Error => {
                if self.thread.read(cx).status() != ThreadStatus::Generating {
                    self.transcript.finish_thinking(0..count);
                }
                self.remeasure_last_group();
                cx.notify();
            }
            _ => {}
        }
    }

    fn sync_transcript_entries(&mut self, entries: Range<usize>, cx: &mut Context<Self>) {
        let thread = self.thread.read(cx);
        let is_generating = thread.status() == ThreadStatus::Generating;
        let awaiting_permission = thread
            .pending_permission_requests()
            .filter_map(|request| {
                let (_, tool_call) =
                    Self::permission_tool_call(thread, request.generic_request()?)?;
                Some(tool_call.id.clone())
            })
            .collect::<HashSet<_>>();
        let mut changed_entries = Vec::new();
        for entry_ix in entries {
            let Some(entry) = thread.entries().get(entry_ix) else {
                break;
            };
            let description = describe_entry(thread, entry, &awaiting_permission, cx);
            if self.transcript.record(entry_ix, description, is_generating) {
                changed_entries.push(entry_ix);
            }
        }
        if !changed_entries.is_empty()
            || self.transcript.entries.len() != self.thread.read(cx).entries().len()
        {
            if let Some(changed) = self.transcript.regroup() {
                self.list_state.remeasure_items(changed);
            }
            // The first entry of a group also draws the steps that still run.
            for entry_ix in changed_entries {
                if let Some(group) = group_containing(&self.transcript.groups, entry_ix) {
                    self.list_state.remeasure_items(group.range.clone());
                }
            }
            cx.notify();
        }
    }

    fn remeasure_last_group(&self) {
        if let Some(group) = self.transcript.groups.last() {
            self.list_state.remeasure_items(group.range.clone());
        }
    }

    fn drawn_group_containing(&self, entry_ix: usize, cx: &Context<Self>) -> Option<&EntryGroup> {
        if self.transcript.shows_every_entry || self.transcript.view_id != cx.entity_id() {
            return None;
        }
        group_containing(&self.transcript.groups, entry_ix)
    }

    /// Whether the entry is hidden behind the line that its group's first entry draws.
    pub(super) fn is_entry_folded(&self, entry_ix: usize, cx: &Context<Self>) -> bool {
        self.drawn_group_containing(entry_ix, cx)
            .is_some_and(|group| !self.transcript.is_open(group))
    }

    /// The entry to scroll to in order to see `entry_ix`, which may be folded.
    pub(super) fn visible_entry_for(&self, entry_ix: usize, cx: &Context<Self>) -> usize {
        self.drawn_group_containing(entry_ix, cx)
            .filter(|group| !self.transcript.is_open(group))
            .map_or(entry_ix, |group| group.range.start)
    }

    pub(super) fn reveal_search_result(&mut self, entry_ix: usize, cx: &mut Context<Self>) {
        let previous = self.transcript.search_result.replace(entry_ix);
        for revealed in previous.into_iter().chain([entry_ix]) {
            if let Some(group) = group_containing(&self.transcript.groups, revealed) {
                self.list_state.remeasure_items(group.range.clone());
            } else if revealed < self.transcript.entries.len() {
                // It can be a message that folds on its own.
                self.list_state.remeasure_items(revealed..revealed + 1);
            }
        }
        cx.notify();
    }

    /// The first line of a message between agents that is long enough to fold. Such messages
    /// are written for the other agent, which tells the user what matters.
    pub(super) fn foldable_message_preview(
        &self,
        message: &acp_thread::SessionMessage,
        cx: &Context<Self>,
    ) -> Option<String> {
        if self.transcript.shows_every_entry || self.transcript.view_id != cx.entity_id() {
            return None;
        }
        let mut source = String::new();
        for block in message.content.blocks() {
            if !block.visible_content(cx) {
                continue;
            }
            // Images and files stay visible.
            source.push_str(block.markdown()?.read(cx).source());
            source.push('\n');
        }
        message_preview(&source)
    }

    pub(super) fn is_search_result(&self, entry_ix: usize) -> bool {
        self.transcript.search_result == Some(entry_ix)
    }

    pub(super) fn is_message_open(&self, entry_ix: usize) -> bool {
        self.transcript.opened_entries.contains(&entry_ix)
            || self.transcript.search_result == Some(entry_ix)
    }

    pub(super) fn toggle_message(&mut self, entry_ix: usize, cx: &mut Context<Self>) {
        if self.is_message_open(entry_ix) {
            self.transcript.opened_entries.remove(&entry_ix);
            if self.transcript.search_result == Some(entry_ix) {
                self.transcript.search_result = None;
            }
        } else {
            if self.list_state.is_following_tail() {
                // The user wants to read the message from the top, not jump past it.
                self.list_state.pause_following_tail();
            }
            self.transcript.opened_entries.insert(entry_ix);
        }
        self.list_state.remeasure_items(entry_ix..entry_ix + 1);
        cx.notify();
    }

    fn toggle_entry_group(&mut self, entry_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = group_containing(&self.transcript.groups, entry_ix).cloned() else {
            return;
        };
        let is_open = self.transcript.is_open(&group);
        if !is_open && self.list_state.is_following_tail() {
            // The user wants to read the entries from the top, not jump past them.
            self.list_state.pause_following_tail();
        }
        self.transcript.set_open(&group, !is_open);
        self.list_state.remeasure_items(group.range);
        self.refresh_thread_search(window, cx);
        cx.notify();
    }

    /// Adds the line for a group above its first entry. Other entries are returned as they are.
    pub(super) fn with_group_line(
        &self,
        entry_ix: usize,
        entry: AnyElement,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(group) = self
            .drawn_group_containing(entry_ix, cx)
            .filter(|group| group.range.start == entry_ix)
        else {
            return entry;
        };
        let is_open = self.transcript.is_open(group);
        let is_live =
            !group.is_finished && self.thread.read(cx).status() == ThreadStatus::Generating;
        let line = if is_live && !is_open {
            self.render_live_steps(group, cx)
        } else {
            self.render_group_summary(group, is_open, cx)
        };
        let background_steps = (!is_live && !is_open)
            .then(|| self.render_background_steps(group, cx))
            .flatten();
        v_flex()
            .w_full()
            .child(line)
            .children(background_steps)
            .when(is_open, |this| this.child(entry))
            .into_any_element()
    }

    fn render_group_summary(
        &self,
        group: &EntryGroup,
        is_open: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let start = group.range.start;
        let summary = summarize_steps(self.transcript.steps(group).map(|(_, _, step)| step));
        let duration = self
            .transcript
            .duration(group)
            .filter(|duration| duration.as_secs() > 0);
        h_flex()
            .id(("entry-group", start))
            .debug_selector(move || format!("entry-group-{start}"))
            .my_1()
            .mx_4()
            .px_1()
            .py_0p5()
            .gap_1p5()
            .rounded_md()
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().colors().ghost_element_hover))
            .child(
                Icon::new(if is_open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(IconSize::XSmall)
                .color(Color::Muted),
            )
            .child(
                div().min_w_0().child(
                    Label::new(summary)
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                ),
            )
            .when_some(duration, |this, duration| {
                this.child(
                    Label::new(format!("· {}", duration_alt_display(duration)))
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .alpha(0.7),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.toggle_entry_group(start, window, cx);
            }))
            .into_any_element()
    }

    /// The commands that still run stay visible while the rest of their group is folded.
    fn render_background_steps(
        &self,
        group: &EntryGroup,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let start = group.range.start;
        let entries = self.thread.read(cx).entries();
        let lines = self
            .transcript
            .steps(group)
            .filter(|(_, _, step)| step.status == StepStatus::Background)
            .map(|(entry_ix, entry, step)| {
                let elapsed = entry
                    .started_at
                    .map(|started_at| started_at.elapsed())
                    .filter(|elapsed| elapsed.as_secs() > 0);
                render_live_step(entries.get(entry_ix), step, true, elapsed, cx)
            })
            .collect::<Vec<_>>();
        if lines.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .id(("background-steps", start))
                .debug_selector(move || format!("background-steps-{start}"))
                .mb_1()
                .mx_5()
                .pl_3()
                .py_0p5()
                .gap_1()
                .border_l_2()
                .border_color(cx.theme().colors().text_accent)
                .cursor_pointer()
                .children(lines)
                .tooltip(Tooltip::text("Show Details"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.toggle_entry_group(start, window, cx);
                }))
                .into_any_element(),
        )
    }

    fn render_live_steps(&self, group: &EntryGroup, cx: &Context<Self>) -> AnyElement {
        let start = group.range.start;
        let entries = self.thread.read(cx).entries();
        let step_count = self.transcript.steps(group).count();
        let earlier_steps = step_count.saturating_sub(VISIBLE_LIVE_STEPS);
        let lines = self
            .transcript
            .steps(group)
            .skip(earlier_steps)
            .map(|(entry_ix, entry, step)| {
                let is_running = match step.kind {
                    StepKind::Thinking => entry_ix + 1 == entries.len(),
                    _ => matches!(step.status, StepStatus::Running | StepStatus::Background),
                };
                let elapsed = entry
                    .started_at
                    .filter(|_| is_running)
                    .map(|started_at| started_at.elapsed())
                    .filter(|elapsed| elapsed.as_secs() > 0);
                render_live_step(entries.get(entry_ix), step, is_running, elapsed, cx)
            })
            .collect::<Vec<_>>();
        v_flex()
            .id(("live-steps", start))
            .debug_selector(move || format!("live-steps-{start}"))
            .my_1p5()
            .mx_5()
            .pl_3()
            .py_0p5()
            .gap_1()
            .border_l_2()
            .border_color(cx.theme().colors().text_accent)
            .cursor_pointer()
            .when(earlier_steps > 0, |this| {
                this.child(
                    Label::new(if earlier_steps == 1 {
                        "1 earlier step".to_string()
                    } else {
                        format!("{earlier_steps} earlier steps")
                    })
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .alpha(0.7),
                )
            })
            .children(lines)
            .tooltip(Tooltip::text("Show Details"))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.toggle_entry_group(start, window, cx);
            }))
            .into_any_element()
    }
}

fn render_live_step(
    entry: Option<&AgentThreadEntry>,
    step: &Step,
    is_running: bool,
    elapsed: Option<Duration>,
    cx: &App,
) -> AnyElement {
    let icon = if is_running {
        Icon::new(IconName::LoadCircle)
            .size(IconSize::Small)
            .color(Color::Accent)
            .with_rotate_animation(2)
            .into_any_element()
    } else if step.status == StepStatus::Failed {
        Icon::new(IconName::Close)
            .size(IconSize::Small)
            .color(Color::Muted)
            .into_any_element()
    } else {
        Icon::new(IconName::Check)
            .size(IconSize::Small)
            .color(Color::Success)
            .into_any_element()
    };
    let label = match entry {
        Some(AgentThreadEntry::ToolCall(tool_call)) => {
            let label = tool_call.label.read(cx);
            plain_step_label(label.source(), !label.options().parse_links_only)
        }
        _ => String::new(),
    };
    let verb = match (step.kind, is_running) {
        (StepKind::Thinking, true) => Some("Thinking"),
        (StepKind::Thinking, false) => Some("Thought"),
        (StepKind::Command, true) => Some("Running"),
        (StepKind::Command, false) => Some("Ran"),
        _ => None,
    };
    let color = if is_running {
        Color::Default
    } else {
        Color::Muted
    };
    h_flex()
        .min_w_0()
        .gap_2()
        .child(icon)
        .when_some(verb, |this, verb| {
            this.child(Label::new(verb).size(LabelSize::Small).color(color))
        })
        .when(!label.is_empty(), |this| {
            this.child(
                div().min_w_0().child(
                    Label::new(label)
                        .size(LabelSize::Small)
                        .color(color)
                        .when(step.kind == StepKind::Command, |label| {
                            label.buffer_font(cx)
                        })
                        .truncate(),
                ),
            )
        })
        .when_some(elapsed, |this, elapsed| {
            this.child(
                Label::new(duration_alt_display(elapsed))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
        })
        .into_any_element()
}

fn describe_entry(
    thread: &AcpThread,
    entry: &AgentThreadEntry,
    awaiting_permission: &HashSet<acp_v2::ToolCallId>,
    cx: &App,
) -> EntryDescription {
    if entry.is_indented() {
        return EntryDescription::Visible;
    }
    match entry {
        AgentThreadEntry::AssistantMessage(message) => {
            let has_text = message.chunks.iter().any(|chunk| match chunk {
                // The source can be ahead of the text that is revealed while streaming.
                AssistantMessageChunk::Message { block, .. } => {
                    block.visible_content(cx)
                        || block.source_blocks().iter().any(|block| match block {
                            acp_v2::ContentBlock::Text(text) => !text.text.trim().is_empty(),
                            _ => true,
                        })
                }
                AssistantMessageChunk::Thought { .. } => false,
            });
            let has_thoughts = message.chunks.iter().any(|chunk| match chunk {
                AssistantMessageChunk::Thought { block, .. } => block.visible_content(cx),
                AssistantMessageChunk::Message { .. } => false,
            });
            if has_text {
                EntryDescription::Visible
            } else if has_thoughts {
                EntryDescription::Step(Step {
                    kind: StepKind::Thinking,
                    status: StepStatus::Done,
                    file: None,
                })
            } else {
                EntryDescription::Blank
            }
        }
        AgentThreadEntry::ToolCall(tool_call) => {
            if awaiting_permission.contains(&tool_call.id)
                || thread.is_user_authored_scroll_target(entry)
            {
                EntryDescription::Visible
            } else {
                describe_tool_call(tool_call, cx)
            }
        }
        AgentThreadEntry::Elicitation(elicitation_id) => {
            if thread
                .elicitation(elicitation_id)
                .is_some_and(|(_, elicitation)| should_render_elicitation(elicitation))
            {
                EntryDescription::Visible
            } else {
                EntryDescription::Blank
            }
        }
        AgentThreadEntry::UserMessage(_)
        | AgentThreadEntry::SessionMessage(_)
        | AgentThreadEntry::ContextCompaction(_) => EntryDescription::Visible,
    }
}

fn describe_tool_call(tool_call: &ToolCall, cx: &App) -> EntryDescription {
    let is_conversation = tool_name(tool_call).is_some_and(|name| {
        matches!(
            name,
            "Agent" | "AskUserQuestion" | "EnterPlanMode" | "ExitPlanMode" | "Task"
        )
    });
    if is_conversation
        || tool_call.is_subagent()
        || edit_card::is_edit(tool_call)
        || tool_call
            .content()
            .iter()
            .any(|content| matches!(content, ToolCallContent::SessionReference(_)))
    {
        return EntryDescription::Visible;
    }
    let kind = match tool_call.kind() {
        acp_v2::ToolKind::Delete | acp_v2::ToolKind::Move | acp_v2::ToolKind::SwitchMode => {
            return EntryDescription::Visible;
        }
        _ if tool_call.terminals().next().is_some() => StepKind::Command,
        acp_v2::ToolKind::Execute => StepKind::Command,
        acp_v2::ToolKind::Read => StepKind::Read,
        acp_v2::ToolKind::Search => StepKind::Search,
        acp_v2::ToolKind::Fetch => StepKind::Fetch,
        _ => StepKind::Other,
    };
    let exited_with_error = tool_call.terminals().any(|terminal| {
        terminal
            .read(cx)
            .output()
            .and_then(|output| output.exit_status.exit_code)
            .is_some_and(|exit_code| exit_code != 0)
    });
    let status = match tool_call.status() {
        ToolCallStatus::WaitingForConfirmation | ToolCallStatus::Rejected => {
            return EntryDescription::Visible;
        }
        ToolCallStatus::Canceled if tool_call.content().is_empty() => {
            return EntryDescription::Blank;
        }
        ToolCallStatus::Pending | ToolCallStatus::InProgress | ToolCallStatus::Paused => {
            StepStatus::Running
        }
        ToolCallStatus::Failed => StepStatus::Failed,
        ToolCallStatus::Completed if exited_with_error => StepStatus::Failed,
        ToolCallStatus::Completed
            if tool_call
                .terminals()
                .any(|terminal| terminal.read(cx).output().is_none()) =>
        {
            StepStatus::Background
        }
        ToolCallStatus::Completed | ToolCallStatus::Canceled => StepStatus::Done,
    };
    // Agents routinely look for things that don't exist, and commands that only check something
    // exit with an error as well. The group's line counts these failures.
    if status == StepStatus::Failed
        && !matches!(kind, StepKind::Read | StepKind::Search | StepKind::Command)
    {
        return EntryDescription::Visible;
    }
    let file = match tool_call.locations.as_slice() {
        [location] if kind == StepKind::Read => Some(location.path.clone()),
        _ => None,
    };
    EntryDescription::Step(Step { kind, status, file })
}

/// Over ACP v1, the Claude adapter only names its tools in its own metadata.
fn tool_name(tool_call: &ToolCall) -> Option<&str> {
    tool_call.tool_name.as_deref().or_else(|| {
        tool_call
            .meta
            .as_ref()?
            .get("claudeCode")?
            .get("toolName")?
            .as_str()
    })
}
