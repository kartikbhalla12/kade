use super::*;
use crate::move_chat::{self, ChatDestination};
use project::git_store::{GitStoreEvent, RepositoryEvent};

/// A chat that was moved here from another workspace.
pub(crate) struct Relocation {
    /// The workspace that it comes from.
    from: SharedString,
    /// How long the chat was when it was moved. `None` until its history is loaded.
    entry_count: Option<usize>,
    stops_background_work: bool,
    /// The agent still works in the old folder. Changing that restarts it, so it waits until the
    /// agent is done.
    is_pending: bool,
}

impl Relocation {
    pub(crate) fn new(from: SharedString, stops_background_work: bool) -> Self {
        Self {
            from,
            entry_count: None,
            stops_background_work,
            is_pending: false,
        }
    }
}

struct MoveOffer {
    tool_call_id: acp_v2::ToolCallId,
    destination: ChatDestination,
}

struct MovedFrom {
    name: SharedString,
    entry_count: usize,
}

/// What a chat shows about workspaces between its messages.
pub(super) struct WorkspaceMarks {
    /// Workspaces that existed before the last message of the user.
    known: HashSet<PathBuf>,
    created: Vec<ChatDestination>,
    /// Older steps can't have made a workspace that is new.
    first_entry_of_turn: usize,
    offer: Option<MoveOffer>,
    moved_from: Option<MovedFrom>,
}

impl WorkspaceMarks {
    pub(super) fn new(thread: &Entity<AcpThread>, cx: &App) -> Self {
        let thread = thread.read(cx);
        Self {
            known: workspace_paths(thread.project(), cx),
            created: Vec::new(),
            first_entry_of_turn: thread.entries().len(),
            offer: None,
            moved_from: None,
        }
    }
}

fn workspace_paths(project: &Entity<Project>, cx: &App) -> HashSet<PathBuf> {
    move_chat::destinations(project.read(cx), cx)
        .into_iter()
        .map(|destination| destination.path)
        .collect()
}

fn contains_text(value: &serde_json::Value, matches: &impl Fn(&str) -> bool) -> bool {
    match value {
        serde_json::Value::String(text) => matches(text),
        serde_json::Value::Array(values) => {
            values.iter().any(|value| contains_text(value, matches))
        }
        serde_json::Value::Object(values) => {
            values.values().any(|value| contains_text(value, matches))
        }
        _ => false,
    }
}

/// Whether a step made the workspace at `path`, or works in it. The user can also make one while
/// the agent works, and that has nothing to do with the chat.
fn uses_workspace(
    tool_name: Option<&str>,
    input: Option<&serde_json::Value>,
    output: Option<&serde_json::Value>,
    path: &Path,
) -> bool {
    if tool_name == Some("EnterWorktree") {
        return true;
    }
    let full_path = path.to_string_lossy();
    let has_full_path = |text: &str| text.contains(full_path.as_ref());
    if input
        .into_iter()
        .chain(output)
        .any(|value| contains_text(value, &has_full_path))
    {
        return true;
    }
    let Some(folder_name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    // The path in `git worktree add ../name` is relative.
    input.is_some_and(|input| {
        contains_text(input, &|text| {
            text.contains("worktree") && text.contains(folder_name)
        })
    })
}

impl ThreadView {
    pub(super) fn has_background_work(&self, cx: &App) -> bool {
        self.has_background_steps()
            || self
                .thread
                .read(cx)
                .background_work()
                .is_some_and(|background_work| !background_work.is_empty())
    }

    pub(super) fn update_workspaces(&mut self, event: &GitStoreEvent, cx: &mut Context<Self>) {
        if !matches!(
            event,
            GitStoreEvent::RepositoryUpdated(_, RepositoryEvent::GitWorktreeListChanged, _)
        ) {
            return;
        }
        let Some(project) = self.project.upgrade() else {
            return;
        };
        let destinations = move_chat::destinations(project.read(cx), cx);
        if let Some(offer) = &self.workspace_marks.offer
            && !destinations
                .iter()
                .any(|destination| destination.path == offer.destination.path)
        {
            self.set_move_offer(None, cx);
        }
        let known = &self.workspace_marks.known;
        self.workspace_marks.created = destinations
            .into_iter()
            .filter(|destination| !known.contains(&destination.path))
            .collect();
        self.offer_new_workspace(cx);
    }

    pub(super) fn look_for_new_workspace(
        &mut self,
        event: &AcpThreadEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            AcpThreadEvent::NewEntry => {
                let entries = self.thread.read(cx).entries();
                if matches!(entries.last(), Some(AgentThreadEntry::UserMessage(_))) {
                    self.workspace_marks.first_entry_of_turn = entries.len();
                    self.workspace_marks.created.clear();
                    if let Some(project) = self.project.upgrade() {
                        self.workspace_marks.known = workspace_paths(&project, cx);
                    }
                } else {
                    self.offer_new_workspace(cx);
                }
            }
            AcpThreadEvent::EntryUpdated(_) | AcpThreadEvent::Stopped { .. } => {
                self.offer_new_workspace(cx);
            }
            _ => {}
        }
    }

    fn offer_new_workspace(&mut self, cx: &mut Context<Self>) {
        if self.workspace_marks.created.is_empty() || !self.can_move_to_workspace(cx) {
            return;
        }
        let marks = &self.workspace_marks;
        let entries = self.thread.read(cx).entries();
        let offer = entries
            .iter()
            .skip(marks.first_entry_of_turn)
            .filter_map(|entry| match entry {
                // Subagents make workspaces that are only for them.
                AgentThreadEntry::ToolCall(tool_call)
                    if !tool_call.is_subagent()
                        && tool_call.status() == ToolCallStatus::Completed =>
                {
                    Some(tool_call)
                }
                _ => None,
            })
            .find_map(|tool_call| {
                let destination = marks.created.iter().find(|destination| {
                    uses_workspace(
                        tool_call.tool_name.as_deref(),
                        tool_call.raw_input.as_ref(),
                        tool_call.raw_output.as_ref(),
                        &destination.path,
                    )
                })?;
                Some(MoveOffer {
                    tool_call_id: tool_call.id.clone(),
                    destination: destination.clone(),
                })
            });
        if let Some(offer) = offer {
            self.workspace_marks
                .known
                .insert(offer.destination.path.clone());
            self.workspace_marks
                .created
                .retain(|destination| destination.path != offer.destination.path);
            self.set_move_offer(Some(offer), cx);
        }
    }

    fn can_move_to_workspace(&self, cx: &App) -> bool {
        self.thread.read(cx).connection().supports_load_session()
            && ThreadMetadataStore::try_global(cx).is_some_and(|store| {
                store
                    .read(cx)
                    .entry(self.root_thread_id)
                    .is_some_and(move_chat::can_move)
            })
    }

    fn set_move_offer(&mut self, offer: Option<MoveOffer>, cx: &mut Context<Self>) {
        self.workspace_marks.offer = offer;
        self.remeasure_entries(cx);
    }

    fn show_moved_from(&mut self, name: SharedString, entry_count: usize, cx: &mut Context<Self>) {
        self.workspace_marks.moved_from = Some(MovedFrom { name, entry_count });
        self.remeasure_entries(cx);
    }

    fn remeasure_entries(&mut self, cx: &mut Context<Self>) {
        self.list_state
            .remeasure_items(0..self.list_state.item_count());
        cx.notify();
    }

    pub(super) fn with_workspace_marks(
        &self,
        entry_ix: usize,
        total_entries: usize,
        entry: &AgentThreadEntry,
        rendered: AnyElement,
        cx: &Context<Self>,
    ) -> AnyElement {
        let marks = &self.workspace_marks;
        let offer = marks.offer.as_ref().filter(|offer| {
            matches!(entry, AgentThreadEntry::ToolCall(tool_call) if tool_call.id == offer.tool_call_id)
        });
        // Loading the chat again can make its history shorter.
        let moved_from = marks
            .moved_from
            .as_ref()
            .filter(|moved| moved.entry_count.min(total_entries) == entry_ix + 1);
        if offer.is_none() && moved_from.is_none() {
            return rendered;
        }
        v_flex()
            .w_full()
            .child(rendered)
            .children(offer.map(|offer| self.render_move_offer(&offer.destination, cx)))
            .children(moved_from.map(|moved| render_moved_from(&moved.name)))
            .into_any_element()
    }

    fn render_move_offer(&self, destination: &ChatDestination, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        div()
            .w_full()
            .px_5()
            .py_1p5()
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap_2()
                    .px_3()
                    .py_2p5()
                    .rounded_md()
                    .border_1()
                    .border_color(colors.border_focused.opacity(0.4))
                    .bg(colors.editor_background)
                    .child(
                        h_flex().h(rems_from_px(20.0_f32)).child(
                            Icon::new(IconName::GitWorktree)
                                .color(Color::Accent)
                                .size(IconSize::Small),
                        ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .gap_1()
                                    .child(Label::new(format!(
                                        "{} now works in",
                                        self.agent_display_name
                                    )))
                                    .child(
                                        Label::new(destination.name.clone())
                                            .weight(gpui::FontWeight::SEMIBOLD),
                                    ),
                            )
                            .child(
                                Label::new("Move this chat there to have it next to those files.")
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            )
                            .child(
                                h_flex()
                                    .pt_2()
                                    .gap_1()
                                    .child(
                                        Button::new("move-chat", "Move Chat")
                                            .style(ButtonStyle::Tinted(TintColor::Accent))
                                            .label_size(LabelSize::Small)
                                            .start_icon(
                                                Icon::new(IconName::ArrowRight)
                                                    .size(IconSize::Small),
                                            )
                                            .on_click(cx.listener(Self::accept_move_offer)),
                                    )
                                    .child(
                                        Button::new("keep-chat", "Keep Here")
                                            .label_size(LabelSize::Small)
                                            .color(Color::Muted)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.set_move_offer(None, cx);
                                            })),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn accept_move_offer(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(offer) = &self.workspace_marks.offer
            && let Some(workspace) = self.workspace.upgrade()
        {
            move_chat::move_chat(
                self.root_thread_id,
                workspace,
                move_chat::Target::Existing(offer.destination.clone()),
                cx,
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn move_offer(&self) -> Option<&ChatDestination> {
        Some(&self.workspace_marks.offer.as_ref()?.destination)
    }

    #[cfg(test)]
    pub(crate) fn moved_from(&self) -> Option<&SharedString> {
        Some(&self.workspace_marks.moved_from.as_ref()?.name)
    }
}

fn render_moved_from(name: &SharedString) -> AnyElement {
    h_flex()
        .w_full()
        .px_5()
        .py_1p5()
        .gap_2()
        .child(Divider::horizontal())
        .child(
            Icon::new(IconName::GitWorktree)
                .color(Color::Accent)
                .size(IconSize::Small),
        )
        .child(
            Label::new(format!("Moved here from {name}"))
                .size(LabelSize::Small)
                .color(Color::Muted),
        )
        .child(Divider::horizontal())
        .into_any_element()
}

impl MovedConversation {
    pub(crate) fn relocate(
        &mut self,
        mut relocation: Relocation,
        work_dirs: PathList,
        cx: &mut App,
    ) {
        if let Some(thread) = &self.thread {
            relocation.entry_count = Some(thread.read(cx).entries().len());
            relocation.is_pending = true;
            thread.update(cx, |thread, cx| thread.set_work_dirs(work_dirs.clone(), cx));
        }
        self.work_dirs = Some(work_dirs);
        self.relocation = Some(relocation);
    }
}

impl ConversationView {
    pub(crate) fn has_background_work(&self, cx: &App) -> bool {
        self.root_thread_view()
            .is_some_and(|view| view.read(cx).has_background_work(cx))
    }

    /// For a chat that wasn't open when it was moved, so that the agent starts in the new folder.
    pub(crate) fn mark_as_moved(&mut self, relocation: Relocation) {
        self.relocation = Some(relocation);
    }

    pub(super) fn continue_relocation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.root_thread_view() else {
            return;
        };
        let Some(relocation) = &mut self.relocation else {
            return;
        };
        let loaded_entries = view.read(cx).thread.read(cx).entries().len();
        let entry_count = *relocation.entry_count.get_or_insert(loaded_entries);
        let from = relocation.from.clone();
        view.update(cx, |view, cx| view.show_moved_from(from, entry_count, cx));
        if relocation.is_pending {
            let thread = view.read(cx).thread.clone();
            self._relocation_subscription =
                Some(cx.observe_in(&thread, window, |this, _, window, cx| {
                    this.finish_relocation(window, cx)
                }));
            self.finish_relocation(window, cx);
        }
    }

    /// Lets the agent work in the new folder, as soon as nothing gets lost by restarting it.
    fn finish_relocation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.root_thread_view() else {
            return;
        };
        let Some(relocation) = self.relocation.as_mut().filter(|it| it.is_pending) else {
            return;
        };
        let thread_view = view.read(cx);
        let thread = thread_view.thread.read(cx);
        let connection = thread.connection().clone();
        let queue = &thread_view.message_queue;
        if !thread.is_idle_for_retention()
            || !connection.supports_load_session()
            || !(queue.is_empty() || queue.is_paused())
            || thread_view.has_background_work(cx) && !relocation.stops_background_work
        {
            return;
        }
        relocation.is_pending = false;
        self._relocation_subscription = None;

        let work_dirs = self.project.read(cx).default_path_list(cx);
        let mut input = thread_view.snapshot_for_reopening(cx);
        input.work_dirs = Some(work_dirs.clone());
        let session_id = input.session_id.clone();
        let title = input.title.clone();
        self.recovery = (!input.is_empty()).then_some(input);
        self.restart_session(
            Some(ExistingSession::ById(session_id)),
            Some(connection),
            Some(work_dirs),
            title,
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_steps_that_use_a_workspace() {
        let path = Path::new("/code/gift-cards");
        let uses = |tool_name, input: serde_json::Value, output: serde_json::Value| {
            uses_workspace(tool_name, Some(&input), Some(&output), path)
        };
        assert!(uses(
            Some("Bash"),
            json!({"command": "git worktree add ../gift-cards -b gifts"}),
            json!("Preparing worktree (new branch 'gifts')"),
        ));
        assert!(uses(
            Some("Bash"),
            json!({"command": "./new-workspace.sh"}),
            json!("Ready in /code/gift-cards"),
        ));
        assert!(uses(
            Some("Edit"),
            json!({"file_path": "/code/gift-cards/src/cart.js"}),
            json!(null),
        ));
        assert!(uses(Some("EnterWorktree"), json!({}), json!(null)));
        assert!(!uses(
            Some("Bash"),
            json!({"command": "grep gift-cards src"}),
            json!("src/gift-cards.js"),
        ));
        assert!(!uses(
            Some("Bash"),
            json!({"command": "git worktree list"}),
            json!("/code/bookshop"),
        ));
    }
}
