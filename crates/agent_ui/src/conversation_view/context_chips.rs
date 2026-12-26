use super::*;
use crate::completion_provider::{AgentContextSelection, AgentContextSource};
use crate::mention_set::{MentionSet, selection_uri, terminal_selection_uri};
use gpui::{EntityId, deferred};
use markdown::FinishedSelection;
use project::ProjectItem as _;
use text::OffsetRangeExt as _;
use ui::IconButtonShape;

/// Selections change on every cursor move, so they are read at most this often.
pub(super) const REFRESH_INTERVAL: Duration = Duration::from_millis(100);
const CHIP_MAX_WIDTH: Pixels = px(260.);
const SELECTION_BAR_WIDTH: Pixels = px(220.);
const SELECTION_BAR_WIDTH_WITH_SIDE_CHAT: Pixels = px(350.);

type MessageContents = (Vec<acp_v2::ContentBlock>, Vec<Entity<Buffer>>);

/// Decides whether the current selection should still be offered. "Handled"
/// selections were sent or dismissed, and stay so until they change.
struct SelectionTracker<Source, Selection> {
    current: Option<(Source, Selection)>,
    handled: Vec<(Source, Selection)>,
}

impl<Source, Selection> Default for SelectionTracker<Source, Selection> {
    fn default() -> Self {
        Self {
            current: None,
            handled: Vec::new(),
        }
    }
}

impl<Source: PartialEq, Selection> SelectionTracker<Source, Selection> {
    /// Returns whether the current selection changed.
    fn set_current(
        &mut self,
        next: Option<(Source, Selection)>,
        is_same: impl Fn(&Selection, &Selection) -> bool,
    ) -> bool {
        if let Some((source, selection)) = &next {
            self.handled.retain(|(handled_source, handled)| {
                handled_source != source || is_same(handled, selection)
            });
        }
        let changed = match (&self.current, &next) {
            (Some((old_source, old)), Some((new_source, new))) => {
                old_source != new_source || !is_same(old, new)
            }
            (None, None) => false,
            _ => true,
        };
        self.current = next;
        changed
    }

    fn pending(
        &self,
        is_same: impl Fn(&Selection, &Selection) -> bool,
    ) -> Option<&(Source, Selection)> {
        self.current.as_ref().filter(|(source, selection)| {
            !self.handled.iter().any(|(handled_source, handled)| {
                handled_source == source && is_same(handled, selection)
            })
        })
    }

    fn mark_handled(&mut self, source: Source, selection: Selection) {
        self.forget_handled(&source);
        self.handled.push((source, selection));
    }

    fn forget_handled(&mut self, source: &Source) {
        self.handled
            .retain(|(handled_source, _)| handled_source != source);
    }
}

fn is_same_selection(
    left: &AgentContextSelection,
    right: &AgentContextSelection,
    cx: &App,
) -> bool {
    match (left, right) {
        (AgentContextSelection::Editor(left), AgentContextSelection::Editor(right)) => {
            left.len() == right.len()
                && left.iter().zip(right).all(
                    |((left_buffer, left_range), (right_buffer, right_range))| {
                        if left_buffer != right_buffer {
                            return false;
                        }
                        // Anchors to the same place can differ after an edit, for
                        // example when the agent changes the selected code.
                        let snapshot = left_buffer.read(cx).text_snapshot();
                        left_range.to_offset(&snapshot) == right_range.to_offset(&snapshot)
                    },
                )
        }
        (AgentContextSelection::Terminal(left), AgentContextSelection::Terminal(right)) => {
            left == right
        }
        _ => false,
    }
}

fn source_is_open(source: &AgentContextSource) -> bool {
    match source {
        AgentContextSource::Editor(editor) => editor.upgrade().is_some(),
        AgentContextSource::TerminalView(terminal_view) => terminal_view.upgrade().is_some(),
        AgentContextSource::TerminalPanel => false,
    }
}

/// Follows the selection and the open file of a workspace.
pub(crate) struct ContextChips {
    workspace: WeakEntity<Workspace>,
    selections: SelectionTracker<AgentContextSource, AgentContextSelection>,
    open_file: Option<ProjectPath>,
    observed_source: Option<(AgentContextSource, Subscription)>,
    refresh_task: Option<Task<()>>,
    _workspace_subscription: Option<Subscription>,
}

impl ContextChips {
    pub(super) fn new(workspace: WeakEntity<Workspace>, cx: &mut Context<Self>) -> Self {
        let workspace_subscription = workspace.upgrade().map(|workspace| {
            cx.subscribe(
                &workspace,
                |this: &mut Self, _, event: &workspace::Event, cx| {
                    if matches!(event, workspace::Event::ActiveItemChanged) {
                        this.schedule_refresh(cx);
                    }
                },
            )
        });
        let mut this = Self {
            workspace,
            selections: SelectionTracker::default(),
            open_file: None,
            observed_source: None,
            refresh_task: None,
            _workspace_subscription: workspace_subscription,
        };
        this.schedule_refresh(cx);
        this
    }

    fn schedule_refresh(&mut self, cx: &mut Context<Self>) {
        if self.refresh_task.is_some() {
            return;
        }
        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REFRESH_INTERVAL).await;
            this.update(cx, |this, cx| {
                this.refresh_task = None;
                this.refresh(cx);
            })
            .ok();
        }));
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let active_source = AgentContextSource::from_active(workspace.read(cx), cx)
            .filter(|source| !matches!(source, AgentContextSource::TerminalPanel));
        self.observe_source(active_source.as_ref(), cx);

        // The last selection stays while the user looks at another tab without
        // selecting anything there, as long as its own tab is open.
        let previous_source = self
            .selections
            .current
            .as_ref()
            .map(|(source, _)| source.clone())
            .filter(|source| Some(source) != active_source.as_ref() && source_is_open(source));
        let mut current = None;
        for source in active_source.into_iter().chain(previous_source) {
            let selection = workspace.update(cx, |workspace, cx| {
                source.read_selection(workspace, false, cx)
            });
            if let Some(selection) = selection {
                current = Some((source, selection));
                break;
            }
            self.selections.forget_handled(&source);
        }
        self.selections
            .handled
            .retain(|(source, _)| source_is_open(source));

        let open_file = {
            let workspace = workspace.read(cx);
            workspace
                .active_item(cx)
                .and_then(|item| item.single_file_project_path(cx))
                .filter(|path| {
                    workspace
                        .project()
                        .read(cx)
                        .entry_for_path(path, cx)
                        .is_some_and(|entry| entry.is_file())
                })
        };

        let selection_changed = {
            let cx: &App = cx;
            self.selections
                .set_current(current, |left, right| is_same_selection(left, right, cx))
        };
        if selection_changed || self.open_file != open_file {
            self.open_file = open_file;
            cx.notify();
        }
    }

    fn observe_source(&mut self, source: Option<&AgentContextSource>, cx: &mut Context<Self>) {
        if self.observed_source.as_ref().map(|(source, _)| source) == source {
            return;
        }
        self.observed_source = source.and_then(|source| {
            let subscription = match source {
                AgentContextSource::Editor(editor) => cx.subscribe(
                    &editor.upgrade()?,
                    |this: &mut Self, _, event: &EditorEvent, cx| {
                        if matches!(event, EditorEvent::SelectionsChanged { .. }) {
                            this.schedule_refresh(cx);
                        }
                    },
                ),
                AgentContextSource::TerminalView(terminal_view) => {
                    let terminal = terminal_view.upgrade()?.read(cx).terminal().clone();
                    cx.subscribe(
                        &terminal,
                        |this: &mut Self, _, event: &terminal::Event, cx| {
                            if matches!(event, terminal::Event::SelectionsChanged) {
                                this.schedule_refresh(cx);
                            }
                        },
                    )
                }
                AgentContextSource::TerminalPanel => return None,
            };
            Some((source.clone(), subscription))
        });
    }

    fn pending_selection(&self, cx: &App) -> Option<&(AgentContextSource, AgentContextSelection)> {
        self.selections
            .pending(|left, right| is_same_selection(left, right, cx))
    }

    fn mark_handled(
        &mut self,
        source: AgentContextSource,
        selection: AgentContextSelection,
        cx: &mut Context<Self>,
    ) {
        self.selections.mark_handled(source, selection);
        cx.notify();
    }
}

struct SelectionForMessage {
    source: AgentContextSource,
    selection: AgentContextSelection,
    /// `None` if the message already mentions the whole selection.
    unmentioned: Option<AgentContextSelection>,
}

fn unmentioned_selection(
    selection: &AgentContextSelection,
    mentions: &MentionSet,
    project: &Project,
    cx: &App,
) -> Option<AgentContextSelection> {
    match selection {
        AgentContextSelection::Editor(ranges) => {
            let ranges = ranges
                .iter()
                .filter(|(buffer, range)| {
                    let buffer_snapshot = buffer.read(cx).text_snapshot();
                    !range.to_offset(&buffer_snapshot).is_empty()
                        && !mentions.contains_selection(
                            &selection_uri(project, buffer, range, cx),
                            || {
                                buffer_snapshot
                                    .text_for_range(range.clone())
                                    .collect::<String>()
                            },
                        )
                })
                .cloned()
                .collect::<Vec<_>>();
            (!ranges.is_empty()).then_some(AgentContextSelection::Editor(ranges))
        }
        AgentContextSelection::Terminal(texts) => {
            let texts = texts
                .iter()
                .filter(|text| {
                    !mentions.contains_selection(&terminal_selection_uri(text), || text.to_string())
                })
                .cloned()
                .collect::<Vec<_>>();
            (!texts.is_empty()).then_some(AgentContextSelection::Terminal(texts))
        }
    }
}

fn starts_with_command(text: &str, mut is_command: impl FnMut(&str) -> bool) -> bool {
    text.trim_start()
        .strip_prefix('/')
        .and_then(|rest| rest.split(char::is_whitespace).next())
        .is_some_and(|name| !name.is_empty() && is_command(name))
}

fn chip_label(uri: &MentionUri, additional_count: usize) -> String {
    let mut label = match uri {
        MentionUri::Selection {
            abs_path,
            line_range,
            ..
        } => {
            let name = abs_path
                .as_deref()
                .and_then(|path| path.file_name())
                .map_or("Untitled".into(), |name| name.to_string_lossy());
            let start = line_range.start() + 1;
            let end = line_range.end() + 1;
            if start == end {
                format!("{name} {start}")
            } else {
                format!("{name} {start}–{end}")
            }
        }
        _ => uri.name(),
    };
    if additional_count > 0 {
        label.push_str(&format!(" +{additional_count}"));
    }
    label
}

/// Separates the blocks, because the transcript and the queue show them inline.
fn append_context(content: &mut Vec<acp_v2::ContentBlock>, context: Vec<acp_v2::ContentBlock>) {
    for (index, block) in context.into_iter().enumerate() {
        let separator = if index == 0 { "\n" } else { " " };
        if let Some(acp_v2::ContentBlock::Text(text)) = content.last_mut() {
            text.text.push_str(separator);
        } else {
            content.push(separator.into());
        }
        content.push(block);
    }
}

fn quote_for_message(existing_text: &str, quoted_text: &str) -> String {
    let separator = if existing_text.is_empty() || existing_text.ends_with("\n\n") {
        ""
    } else if existing_text.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let mut quote = separator.to_string();
    for line in quoted_text.trim_matches('\n').trim_end().lines() {
        quote.push('>');
        if !line.is_empty() {
            quote.push(' ');
            quote.push_str(line);
        }
        quote.push('\n');
    }
    quote.push('\n');
    quote
}

pub(super) struct SelectionBar {
    markdown_id: EntityId,
    selection: FinishedSelection,
}

impl ThreadView {
    pub(super) fn set_context_chips(
        &mut self,
        context_chips: Entity<ContextChips>,
        cx: &mut Context<Self>,
    ) {
        self._subscriptions
            .push(cx.observe(&context_chips, |_, _, cx| cx.notify()));
        self.context_chips = Some(context_chips);
    }

    /// The selection to show above the message box, which is also what the next
    /// message will be sent with.
    fn selection_for_message(&self, cx: &App) -> Option<SelectionForMessage> {
        let message_editor = self.message_editor.read(cx);
        if message_editor.editor().read(cx).read_only(cx) {
            return None;
        }
        let (source, selection) = self
            .context_chips
            .as_ref()?
            .read(cx)
            .pending_selection(cx)?;
        // Text after a command can be taken as its arguments.
        let is_command = starts_with_command(&message_editor.text(cx), |name| {
            self.session_capabilities
                .read()
                .available_commands()
                .iter()
                .any(|command| command.name() == name)
        });
        if is_command {
            return None;
        }
        let project = self.project.upgrade()?;
        let unmentioned = unmentioned_selection(
            selection,
            message_editor.mention_set().read(cx),
            project.read(cx),
            cx,
        );
        Some(SelectionForMessage {
            source: source.clone(),
            selection: selection.clone(),
            unmentioned,
        })
    }

    /// Adds the selection to what is sent from the main message box, and marks it as sent.
    pub(super) fn with_selection_context(
        &self,
        message_editor: &Entity<MessageEditor>,
        contents: Task<Result<MessageContents>>,
        cx: &mut App,
    ) -> Task<Result<MessageContents>> {
        if message_editor != &self.message_editor {
            return contents;
        }
        let Some(context_chips) = self.context_chips.clone() else {
            return contents;
        };
        let Some(SelectionForMessage {
            source,
            selection,
            unmentioned,
        }) = self.selection_for_message(cx)
        else {
            return contents;
        };
        // Terminals often show secrets, so their text is only added with a click.
        if matches!(selection, AgentContextSelection::Terminal(_)) {
            return contents;
        }
        let (context, context_buffers) = unmentioned
            .map(|unmentioned| {
                message_editor
                    .read(cx)
                    .content_for_selection(&unmentioned, cx)
            })
            .unwrap_or_default();

        cx.spawn(async move |cx| {
            let (mut content, mut tracked_buffers) = contents.await?;
            if content.is_empty() {
                return Ok((content, tracked_buffers));
            }
            append_context(&mut content, context);
            tracked_buffers.extend(context_buffers);
            context_chips.update(cx, |context_chips, cx| {
                context_chips.mark_handled(source, selection, cx);
            });
            Ok((content, tracked_buffers))
        })
    }

    pub(super) fn render_context_chips(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let selection = self
            .selection_for_message(cx)
            .filter(|selection| selection.unmentioned.is_some());
        let open_file = self.open_file_to_suggest(selection.as_ref(), cx);
        let selection_chip =
            selection.and_then(|selection| self.render_selection_chip(selection, cx));
        let open_file_chip =
            open_file.map(|(path, name)| Self::render_open_file_chip(path, name, cx));
        if selection_chip.is_none() && open_file_chip.is_none() {
            return None;
        }
        Some(
            h_flex()
                .w_full()
                .flex_none()
                .flex_wrap()
                .gap_1p5()
                .children(selection_chip)
                .children(open_file_chip)
                .into_any_element(),
        )
    }

    fn render_selection_chip(
        &self,
        selection: SelectionForMessage,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let SelectionForMessage {
            source,
            selection,
            unmentioned,
        } = selection;
        let project = self.project.upgrade()?;
        let (uri, count) = match unmentioned? {
            AgentContextSelection::Editor(ranges) => {
                let (buffer, range) = ranges.first()?;
                (
                    selection_uri(project.read(cx), buffer, range, cx),
                    ranges.len(),
                )
            }
            AgentContextSelection::Terminal(texts) => {
                let label = chip_label(
                    &terminal_selection_uri(texts.first()?),
                    texts.len().saturating_sub(1),
                );
                return Some(Self::render_suggestion_chip(
                    "terminal-selection-context-chip",
                    label.into(),
                    "selected",
                    "Add this terminal text to your message",
                    move |message_editor, window, cx| {
                        message_editor.insert_selections(
                            AgentContextSelection::Terminal(texts.clone()),
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
            }
        };

        Some(
            h_flex()
                .id("selection-context-chip")
                .debug_selector(|| "selection-context-chip".into())
                .h_6()
                .min_w_0()
                .max_w(CHIP_MAX_WIDTH)
                .pl_1p5()
                .pr_0p5()
                .gap_1()
                .rounded_md()
                .bg(cx.theme().colors().element_background)
                .child(
                    Icon::new(IconName::Code)
                        .size(IconSize::XSmall)
                        .color(Color::Accent),
                )
                .child(
                    div().min_w_0().child(
                        Label::new(chip_label(&uri, count.saturating_sub(1)))
                            .size(LabelSize::Small)
                            .truncate(),
                    ),
                )
                .child(
                    IconButton::new("dismiss-selection-context", IconName::Close)
                        .shape(IconButtonShape::Square)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .aria_label("Leave out the selection")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(context_chips) = &this.context_chips {
                                context_chips.update(cx, |context_chips, cx| {
                                    context_chips.mark_handled(
                                        source.clone(),
                                        selection.clone(),
                                        cx,
                                    );
                                });
                            }
                        })),
                )
                .tooltip(Tooltip::text("Sent with your next message"))
                .into_any_element(),
        )
    }

    fn open_file_to_suggest(
        &self,
        shown_selection: Option<&SelectionForMessage>,
        cx: &App,
    ) -> Option<(ProjectPath, SharedString)> {
        let message_editor = self.message_editor.read(cx);
        if message_editor.editor().read(cx).read_only(cx) {
            return None;
        }
        let path = self.context_chips.as_ref()?.read(cx).open_file.clone()?;
        if let Some(AgentContextSelection::Editor(ranges)) =
            shown_selection.and_then(|selection| selection.unmentioned.as_ref())
            && ranges
                .iter()
                .any(|(buffer, _)| buffer.read(cx).project_path(cx).as_ref() == Some(&path))
        {
            return None;
        }
        let abs_path = self.project.upgrade()?.read(cx).absolute_path(&path, cx)?;
        let name = SharedString::from(abs_path.file_name()?.to_string_lossy().into_owned());
        let is_mentioned = message_editor
            .mention_set()
            .read(cx)
            .mentions()
            .contains(&MentionUri::File { abs_path });
        (!is_mentioned).then_some((path, name))
    }

    fn render_open_file_chip(
        path: ProjectPath,
        name: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        Self::render_suggestion_chip(
            "open-file-context-chip",
            name,
            "open file",
            "Add this file to your message",
            move |message_editor, window, cx| {
                message_editor.insert_dragged_files(vec![path.clone()], Vec::new(), window, cx);
            },
            cx,
        )
    }

    fn render_suggestion_chip(
        id: &'static str,
        name: SharedString,
        description: &'static str,
        tooltip: &'static str,
        add: impl Fn(&mut MessageEditor, &mut Window, &mut Context<MessageEditor>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .id(id)
            .debug_selector(move || id.into())
            .h_6()
            .min_w_0()
            .max_w(CHIP_MAX_WIDTH)
            .px_1p5()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_dashed()
            .border_color(cx.theme().colors().border)
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().colors().element_hover))
            .child(
                Icon::new(IconName::Plus)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                div()
                    .min_w_0()
                    .child(Label::new(name).size(LabelSize::Small).truncate()),
            )
            .child(
                div().flex_none().child(
                    Label::new(description)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            )
            .tooltip(Tooltip::text(tooltip))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.message_editor.update(cx, |message_editor, cx| {
                    add(message_editor, window, cx);
                });
                this.message_editor.focus_handle(cx).focus(window, cx);
            }))
            .into_any_element()
    }

    pub(super) fn with_selection_bar(
        &self,
        markdown: &Entity<Markdown>,
        element: MarkdownElement,
        cx: &Context<Self>,
    ) -> AnyElement {
        if self.context_chips.is_none() {
            return element.into_any();
        }
        let markdown_id = markdown.entity_id();
        let this = cx.weak_entity();
        let element = element.on_selection_end(move |selection, _, cx| {
            this.update(cx, |this, cx| {
                this.selection_bar = Some(SelectionBar {
                    markdown_id,
                    selection,
                });
                cx.notify();
            })
            .ok();
        });
        div()
            .relative()
            .w_full()
            .child(element)
            .children(
                self.selection_bar
                    .as_ref()
                    .filter(|selection_bar| selection_bar.markdown_id == markdown_id)
                    .map(|selection_bar| {
                        self.render_selection_bar(selection_bar.selection.clone(), cx)
                    }),
            )
            .into_any_element()
    }

    fn render_selection_bar(&self, selection: FinishedSelection, cx: &Context<Self>) -> AnyElement {
        let FinishedSelection {
            text,
            markdown,
            position,
            element_width,
        } = selection;
        let can_ask_in_side_chat = self.can_ask_in_side_chat(cx);
        let bar_width = if can_ask_in_side_chat {
            SELECTION_BAR_WIDTH_WITH_SIDE_CHAT
        } else {
            SELECTION_BAR_WIDTH
        };
        let quote = text.to_string();
        let left = position.x.min(element_width - bar_width).max(px(0.));

        div()
            .absolute()
            .top(position.y + px(4.))
            .left(left)
            .child(deferred(
                h_flex()
                    .id("message-selection-bar")
                    .debug_selector(|| "message-selection-bar".into())
                    .occlude()
                    .p_1()
                    .gap_1()
                    .elevation_2(cx)
                    // The markdown drops its selection on the mouse press that starts a
                    // click on this bar, so the bar can't depend on that selection.
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.dismiss_selection_bar(cx);
                    }))
                    .child(
                        Button::new("ask-about-selection", "Ask about this")
                            .label_size(LabelSize::Small)
                            .start_icon(
                                Icon::new(IconName::Quote)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.ask_about(&markdown, window, cx);
                            })),
                    )
                    .when(can_ask_in_side_chat, |this| {
                        this.child(
                            Button::new("ask-in-side-chat", "Ask in side chat")
                                .label_size(LabelSize::Small)
                                .start_icon(
                                    Icon::new(IconName::Chat)
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.ask_in_side_chat(quote.clone().into(), window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("copy-message-selection", "Copy")
                            .label_size(LabelSize::Small)
                            .start_icon(
                                Icon::new(IconName::Copy)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                                this.dismiss_selection_bar(cx);
                            })),
                    ),
            ))
            .into_any_element()
    }

    pub(super) fn dismiss_selection_bar(&mut self, cx: &mut Context<Self>) {
        if self.selection_bar.take().is_some() {
            cx.notify();
        }
    }

    /// Quotes the text at the end of the message box and focuses the box.
    pub(super) fn ask_about(
        &mut self,
        quoted_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_selection_bar(cx);
        if self.parent_session_id.is_some() {
            // A sub-agent has no message box, so the quote goes to the main chat's.
            let server_view = self.server_view.clone();
            let quoted_text = quoted_text.to_string();
            cx.defer_in(window, move |this, window, cx| {
                if !this.is_beside_chat(cx) {
                    this.close_subagent(window, cx);
                }
                window.defer(cx, move |window, cx| {
                    let main_chat = server_view
                        .read_with(cx, |server_view, _| server_view.root_thread_view())
                        .log_err()
                        .flatten();
                    if let Some(main_chat) = main_chat {
                        main_chat.update(cx, |main_chat, cx| {
                            main_chat.ask_about(&quoted_text, window, cx);
                        });
                    }
                });
            });
            return;
        }
        self.message_editor.update(cx, |message_editor, cx| {
            let existing_text = message_editor.text(cx);
            let quote = quote_for_message(&existing_text, quoted_text);
            let editor = message_editor.editor().clone();
            editor.update(cx, |editor, cx| {
                // `Editor::insert` would indent the quoted lines.
                editor.transact(window, cx, |editor, _, cx| {
                    let end = editor.buffer().read(cx).len(cx);
                    editor.edit([(end..end, quote)], cx);
                });
            });
            let end = message_editor.text(cx).len();
            message_editor.set_cursor_offset(end, window, cx);
        });
        self.message_editor.focus_handle(cx).focus(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mention_set::Mention;
    use editor::display_map::CreaseId;
    use gpui::TestAppContext;

    fn is_same(left: &u32, right: &u32) -> bool {
        left == right
    }

    fn pending(tracker: &SelectionTracker<&'static str, u32>) -> Option<u32> {
        tracker.pending(is_same).map(|(_, selection)| *selection)
    }

    #[test]
    fn test_selection_is_offered_until_handled() {
        let mut tracker = SelectionTracker::default();
        assert_eq!(pending(&tracker), None);
        assert!(tracker.set_current(Some(("login.ts", 1)), is_same));
        assert!(!tracker.set_current(Some(("login.ts", 1)), is_same));
        assert_eq!(pending(&tracker), Some(1));

        tracker.mark_handled("login.ts", 1);
        assert_eq!(pending(&tracker), None);
        assert!(!tracker.set_current(Some(("login.ts", 1)), is_same));
        assert_eq!(pending(&tracker), None);
    }

    #[test]
    fn test_changed_selection_is_offered_again() {
        let mut tracker = SelectionTracker::default();
        tracker.set_current(Some(("login.ts", 1)), is_same);
        tracker.mark_handled("login.ts", 1);
        tracker.set_current(Some(("login.ts", 2)), is_same);
        assert_eq!(pending(&tracker), Some(2));
        tracker.set_current(Some(("login.ts", 1)), is_same);
        assert_eq!(pending(&tracker), Some(1));
    }

    #[test]
    fn test_handled_selection_stays_handled_when_switching_files() {
        let mut tracker = SelectionTracker::default();
        tracker.set_current(Some(("login.ts", 1)), is_same);
        tracker.mark_handled("login.ts", 1);
        tracker.set_current(Some(("session.ts", 1)), is_same);
        assert_eq!(pending(&tracker), Some(1));
        tracker.set_current(Some(("login.ts", 1)), is_same);
        assert_eq!(pending(&tracker), None);
    }

    #[test]
    fn test_selection_made_while_sending_is_still_offered() {
        let mut tracker = SelectionTracker::default();
        tracker.set_current(Some(("login.ts", 1)), is_same);
        tracker.set_current(Some(("login.ts", 2)), is_same);
        tracker.mark_handled("login.ts", 1);
        assert_eq!(pending(&tracker), Some(2));
    }

    #[test]
    fn test_reselecting_after_clearing_offers_again() {
        let mut tracker = SelectionTracker::default();
        tracker.set_current(Some(("login.ts", 1)), is_same);
        tracker.mark_handled("login.ts", 1);
        tracker.forget_handled(&"login.ts");
        assert!(tracker.set_current(None, is_same));
        tracker.set_current(Some(("login.ts", 1)), is_same);
        assert_eq!(pending(&tracker), Some(1));
    }

    #[gpui::test]
    fn test_mentioned_selection_is_a_duplicate_only_with_the_same_text(cx: &mut TestAppContext) {
        let uri = terminal_selection_uri("one\ntwo");
        let mut mentions = MentionSet::new(WeakEntity::new_invalid(), None);
        assert!(!mentions.contains_selection(&uri, || "one\ntwo".into()));
        cx.update(|cx| {
            mentions.insert_mention(
                CreaseId::default(),
                uri.clone(),
                Task::ready(Ok(Mention::Text {
                    content: "one\ntwo".into(),
                    tracked_buffers: Vec::new(),
                }))
                .shared(),
                None,
                cx,
            );
        });
        assert!(mentions.contains_selection(&uri, || "one\ntwo".into()));
        assert!(!mentions.contains_selection(&uri, || "three\nfour".into()));
        assert!(!mentions.contains_selection(&terminal_selection_uri("one"), || "one".into()));
    }

    #[test]
    fn test_starts_with_command() {
        let is_command = |name: &str| name == "compact";
        assert!(starts_with_command("/compact", is_command));
        assert!(starts_with_command("  /compact keep the plan", is_command));
        assert!(!starts_with_command("/usr/bin is missing", is_command));
        assert!(!starts_with_command("/ compact", is_command));
        assert!(!starts_with_command("run /compact", is_command));
    }

    #[test]
    fn test_chip_label() {
        let uri = |line_range| MentionUri::Selection {
            abs_path: Some("/project/src/login.ts".into()),
            line_range,
            column: None,
        };
        assert_eq!(chip_label(&uri(41..=57), 0), "login.ts 42–58");
        assert_eq!(chip_label(&uri(41..=41), 0), "login.ts 42");
        assert_eq!(chip_label(&uri(41..=57), 2), "login.ts 42–58 +2");
        assert_eq!(
            chip_label(&terminal_selection_uri("one\ntwo"), 0),
            "Terminal (2 lines)"
        );
    }

    #[test]
    fn test_append_context_separates_blocks() {
        let text = |text: &str| acp_v2::ContentBlock::from(text);
        let mut content = vec![text("Fix it")];
        append_context(&mut content, Vec::new());
        assert_eq!(content, vec![text("Fix it")]);

        let link = |name: &str| {
            acp_v2::ContentBlock::ResourceLink(acp_v2::ResourceLink::new(name, "file:///a"))
        };
        append_context(&mut content, vec![link("a"), link("b")]);
        assert_eq!(
            content,
            vec![text("Fix it\n"), link("a"), text(" "), link("b")]
        );
    }

    #[test]
    fn test_quote_for_message() {
        assert_eq!(quote_for_message("", "one\n\ntwo\n"), "> one\n>\n> two\n\n");
        assert_eq!(quote_for_message("Why?", "one"), "\n\n> one\n\n");
        assert_eq!(quote_for_message("Why?\n", "one"), "\n> one\n\n");
        assert_eq!(quote_for_message("Why?\n\n", "one"), "> one\n\n");
    }
}
