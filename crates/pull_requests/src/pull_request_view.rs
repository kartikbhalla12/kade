//! The tab of one pull request.

use crate::{
    comment_ui::{
        CommentEditor, CommentEditorEvent, avatar, comment_markdown, first_line, open_in_claude,
        open_web_url, relative_time, show_images,
    },
    github::{
        self, Check, CheckState, CommitSummary, DiffSide, GitHubClient, MergeMethod, MergeOutcome,
        MergeStatus, PullRequest, PullRequestState, ReviewState, ReviewThread, ReviewVerdict,
        TimelineItem,
    },
    pull_request_files::{FilesEvent, PullRequestFiles},
    store::{Drafts, PullRequestStore},
};
use anyhow::Result;
use collections::HashMap;
use gpui::{
    Anchor, AnyElement, App, Context, DismissEvent, Empty, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, ListAlignment, ListState, PromptLevel, Render, ScrollHandle,
    SharedString, Subscription, Task, WeakEntity, Window, canvas, list,
};
use markdown::{Markdown, MarkdownOptions};
use project::{Project, git_store::Repository, project_settings::ProjectSettings};
use settings::Settings as _;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use ui::{
    Callout, Chip, ContextMenu, PopoverMenu, PopoverMenuHandle, TintColor, Tooltip,
    WithScrollbar as _, prelude::*,
};
use util::ResultExt as _;
use workspace::{Item, Workspace, item::ItemEvent};
use zed_actions::jira::OpenIssue;

const MAX_AGE: Duration = Duration::from_secs(60);
const MERGE_STATUS_POLL_INTERVAL: Duration = Duration::from_secs(3);
const MAX_MERGE_STATUS_POLLS: usize = 5;
const SIDEBAR_MIN_VIEW_WIDTH: Pixels = px(860.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewTab {
    Conversation,
    Files,
    Commits,
    Checks,
}

/// The rows of the conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Description,
    /// Only in a narrow tab. Otherwise, the details are in the sidebar.
    Details,
    Timeline(usize),
    Threads,
    Merge,
    NewComment,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum EditTarget {
    Body,
    Comment(SharedString),
}

struct Edit {
    editor: Entity<CommentEditor>,
    /// Tells whether someone else changed the text in the meantime.
    original: SharedString,
    _subscription: Subscription,
}

pub enum PullRequestViewEvent {
    TitleChanged,
}

pub struct PullRequestView {
    /// Taken when the tab was opened, so that switching projects or accounts
    /// can't send a change to another repository.
    client: GitHubClient,
    repository: Entity<Repository>,
    store: Entity<PullRequestStore>,
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    number: u64,
    title: SharedString,
    pull_request: Option<Arc<PullRequest>>,
    loaded_at: Option<Instant>,
    is_loading: bool,
    load_error: Option<SharedString>,
    action_error: Option<SharedString>,
    /// The ID of the button whose request is running.
    running: Option<&'static str>,
    merge_status_polls: usize,
    active_tab: ViewTab,
    files: Option<Entity<PullRequestFiles>>,
    rows: Vec<Row>,
    list_state: ListState,
    commits_scroll_handle: ScrollHandle,
    checks_scroll_handle: ScrollHandle,
    markdown: HashMap<SharedString, Entity<Markdown>>,
    edits: HashMap<EditTarget, Edit>,
    new_comment: Entity<CommentEditor>,
    review_text: Entity<CommentEditor>,
    review_verdict: ReviewVerdict,
    review_menu: PopoverMenuHandle<ReviewForm>,
    merge_method: Option<MergeMethod>,
    has_room_for_sidebar: bool,
    focus_handle: FocusHandle,
    load_task: Task<()>,
    poll_task: Task<()>,
    _subscriptions: Vec<Subscription>,
    _files_subscription: Option<Subscription>,
}

impl PullRequestView {
    /// Activates the tab of this pull request when it is already open.
    pub fn open(
        store: Entity<PullRequestStore>,
        number: u64,
        title: SharedString,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let (client, repository) = {
            let store = store.read(cx);
            (store.client().cloned(), store.repository().cloned())
        };
        let (Some(client), Some(repository)) = (client, repository) else {
            workspace.show_error("Kade is not connected to GitHub for this project", cx);
            return;
        };

        let existing = workspace.items_of_type::<Self>(cx).find(|view| {
            let view = view.read(cx);
            view.number == number && view.client.repository() == client.repository()
        });
        if let Some(view) = existing {
            workspace.activate_item(&view, true, true, window, cx);
            view.update(cx, |view, cx| view.reload_if_old(window, cx));
            return;
        }

        let project = workspace.project().clone();
        let weak_workspace = workspace.weak_handle();
        let view = cx.new(|cx| {
            Self::new(
                client,
                repository,
                store,
                project,
                weak_workspace,
                number,
                title,
                window,
                cx,
            )
        });
        workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
    }

    fn new(
        client: GitHubClient,
        repository: Entity<Repository>,
        store: Entity<PullRequestStore>,
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        number: u64,
        title: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let drafts = store.update(cx, |store, _| {
            store.take_drafts(client.repository().clone(), number)
        });
        let new_comment =
            cx.new(|cx| CommentEditor::new("Write a comment…", &drafts.comment, window, cx));
        let review_text = cx
            .new(|cx| CommentEditor::new("Overall comment (optional)", &drafts.review, window, cx));
        let subscriptions = vec![
            cx.on_release(|this, cx| {
                let drafts = Drafts {
                    comment: this.new_comment.read(cx).text(cx),
                    review: this.review_text.read(cx).text(cx),
                };
                let repository = this.client.repository().clone();
                let number = this.number;
                this.store.update(cx, |store, _| {
                    store.keep_drafts(repository, number, drafts);
                });
            }),
            cx.observe(&repository, |_, _, cx| cx.notify()),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() && this.is_shown(cx) {
                    this.reload_if_old(window, cx);
                }
            }),
            cx.subscribe_in(&new_comment, window, |this, _, event, window, cx| {
                if matches!(event, CommentEditorEvent::Submit) {
                    this.add_comment(window, cx);
                }
            }),
            cx.subscribe_in(
                &review_text,
                window,
                |this, _, event, window, cx| match event {
                    CommentEditorEvent::Submit => this.submit_review(window, cx),
                    CommentEditorEvent::Cancel => this.review_menu.hide(cx),
                },
            ),
        ];
        let mut this = Self {
            client,
            repository,
            store,
            project,
            workspace,
            number,
            title,
            pull_request: None,
            loaded_at: None,
            is_loading: false,
            load_error: None,
            action_error: None,
            running: None,
            merge_status_polls: 0,
            active_tab: ViewTab::Conversation,
            files: None,
            rows: Vec::new(),
            list_state: ListState::new(0, ListAlignment::Top, px(800.)),
            commits_scroll_handle: ScrollHandle::new(),
            checks_scroll_handle: ScrollHandle::new(),
            markdown: HashMap::default(),
            edits: HashMap::default(),
            new_comment,
            review_text,
            review_verdict: ReviewVerdict::Comment,
            review_menu: PopoverMenuHandle::default(),
            merge_method: None,
            has_room_for_sidebar: true,
            focus_handle: cx.focus_handle(),
            load_task: Task::ready(()),
            poll_task: Task::ready(()),
            _subscriptions: subscriptions,
            _files_subscription: None,
        };
        this.reload(window, cx);
        this
    }

    fn is_shown(&self, cx: &Context<Self>) -> bool {
        let id = cx.entity_id();
        self.workspace.upgrade().is_some_and(|workspace| {
            workspace.read(cx).panes().iter().any(|pane| {
                pane.read(cx)
                    .active_item()
                    .is_some_and(|item| item.item_id() == id)
            })
        })
    }

    fn reload_if_old(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_old = self
            .loaded_at
            .is_none_or(|loaded_at| loaded_at.elapsed() > MAX_AGE);
        if is_old && !self.is_loading {
            self.reload(window, cx);
        }
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.merge_status_polls = 0;
        self.load(window, cx);
    }

    /// Replaces a load that is already running, because it could have started
    /// before the change that this one has to show.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_loading = true;
        self.poll_task = Task::ready(());
        let client = self.client.clone();
        let number = self.number;
        let request = cx.background_spawn(async move { client.load(number).await });
        self.load_task = cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                this.is_loading = false;
                match result {
                    Ok(pull_request) => {
                        this.load_error = None;
                        this.loaded_at = Some(Instant::now());
                        this.set_pull_request(Arc::new(pull_request), window, cx);
                    }
                    Err(error) => {
                        this.load_error =
                            Some(format!("Could not load the pull request: {error:#}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    fn set_pull_request(
        &mut self,
        pull_request: Arc<PullRequest>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.title != pull_request.summary.title {
            self.title = pull_request.summary.title.clone();
            cx.emit(PullRequestViewEvent::TitleChanged);
        }
        self.pull_request = Some(pull_request.clone());
        self.update_markdown(&pull_request, cx);
        self.update_rows(&pull_request);

        if self.active_tab == ViewTab::Files {
            self.ensure_files(window, cx);
        }
        if let Some(files) = &self.files {
            files.update(cx, |files, cx| {
                files.set_pull_request(pull_request.clone(), window, cx)
            });
        }

        // GitHub only starts to work out whether it can merge when it is asked.
        if pull_request.merge_status == MergeStatus::Unknown
            && is_open(&pull_request)
            && self.merge_status_polls < MAX_MERGE_STATUS_POLLS
        {
            self.merge_status_polls += 1;
            self.poll_task = cx.spawn_in(window, async move |this, cx| {
                cx.background_executor()
                    .timer(MERGE_STATUS_POLL_INTERVAL)
                    .await;
                this.update_in(cx, |this, window, cx| {
                    if !this.is_loading {
                        this.load(window, cx);
                    }
                })
                .ok();
            });
        }
    }

    fn update_markdown(&mut self, pull_request: &PullRequest, cx: &mut Context<Self>) {
        let mut texts = vec![(body_key(), pull_request.body.clone())];
        for (index, item) in pull_request.timeline.iter().enumerate() {
            match item {
                TimelineItem::Comment(comment) => {
                    texts.push((comment.id.clone(), comment.body.clone()));
                }
                TimelineItem::Review { body, .. } if !body.trim().is_empty() => {
                    texts.push((review_key(index), body.clone()));
                }
                TimelineItem::Review { .. } | TimelineItem::Commit(_) => {}
            }
        }

        let languages = self.project.read(cx).languages().clone();
        let mut previous = std::mem::take(&mut self.markdown);
        for (key, text) in texts {
            let text: SharedString = if text.contains('\r') {
                text.replace("\r\n", "\n").into()
            } else {
                text
            };
            let text: SharedString = show_images(&text).into();
            let markdown = match previous.remove(&key) {
                Some(markdown) => {
                    if markdown.read(cx).source() != &text {
                        markdown.update(cx, |markdown, cx| markdown.reset(text, cx));
                    }
                    markdown
                }
                None => cx.new(|cx| {
                    Markdown::new_with_options(
                        text,
                        Some(languages.clone()),
                        None,
                        MarkdownOptions {
                            parse_html: true,
                            defer_parsing: true,
                            ..MarkdownOptions::default()
                        },
                        cx,
                    )
                }),
            };
            self.markdown.insert(key, markdown);
        }
    }

    /// Only touches the rows that differ, which keeps the scroll position.
    fn update_rows(&mut self, pull_request: &PullRequest) {
        let mut rows = vec![Row::Description];
        if !self.has_room_for_sidebar {
            rows.push(Row::Details);
        }
        rows.extend((0..pull_request.timeline.len()).map(Row::Timeline));
        if submitted_threads(pull_request).next().is_some() {
            rows.push(Row::Threads);
        }
        rows.extend([Row::Merge, Row::NewComment]);

        let unchanged_start = self
            .rows
            .iter()
            .zip(&rows)
            .take_while(|(old, new)| old == new)
            .count();
        let unchanged_end = self
            .rows
            .iter()
            .skip(unchanged_start)
            .rev()
            .zip(rows.iter().skip(unchanged_start).rev())
            .take_while(|(old, new)| old == new)
            .count();
        self.list_state.splice(
            unchanged_start..self.rows.len() - unchanged_end,
            rows.len() - unchanged_end - unchanged_start,
        );
        self.rows = rows;
        self.list_state.remeasure();
    }

    fn select_tab(&mut self, tab: ViewTab, window: &mut Window, cx: &mut Context<Self>) {
        self.active_tab = tab;
        if tab == ViewTab::Files {
            self.ensure_files(window, cx);
        }
        cx.notify();
    }

    fn ensure_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.files.is_some() {
            return;
        }
        let (Some(pull_request), Some(workspace)) =
            (self.pull_request.clone(), self.workspace.upgrade())
        else {
            return;
        };
        let client = self.client.clone();
        let repository = self.repository.clone();
        let project = self.project.clone();
        let is_narrow = !self.has_room_for_sidebar;
        let files = cx.new(|cx| {
            let mut files = PullRequestFiles::new(
                client,
                pull_request,
                repository,
                project,
                workspace,
                window,
                cx,
            );
            files.set_narrow(is_narrow, cx);
            files
        });
        self._files_subscription =
            Some(
                cx.subscribe_in(&files, window, |this, _, event, window, cx| match event {
                    FilesEvent::Changed => this.reload(window, cx),
                }),
            );
        self.files = Some(files);
    }

    fn reveal_thread(
        &mut self,
        path: SharedString,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_tab(ViewTab::Files, window, cx);
        if let Some(files) = &self.files {
            files.update(cx, |files, cx| files.reveal(&path, line, window, cx));
        }
    }

    /// Sends a change to GitHub. The text in `editor` can't be edited meanwhile,
    /// so what `on_success` clears is what was sent.
    fn run<T: Send + 'static>(
        &mut self,
        id: &'static str,
        editor: Option<Entity<CommentEditor>>,
        request: impl Future<Output = Result<T>> + Send + 'static,
        on_success: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running.is_some() {
            return;
        }
        self.running = Some(id);
        self.action_error = None;
        if let Some(editor) = &editor {
            editor.update(cx, |editor, cx| editor.set_read_only(true, cx));
        }
        cx.notify();

        let request = cx.background_spawn(request);
        // Detached, because closing the tab must not cancel a change halfway.
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                this.running = None;
                if let Some(editor) = &editor {
                    editor.update(cx, |editor, cx| editor.set_read_only(false, cx));
                }
                match result {
                    Ok(value) => {
                        on_success(this, value, window, cx);
                        this.reload(window, cx);
                        this.store.update(cx, |store, cx| store.refresh(cx));
                    }
                    Err(error) => {
                        log::error!("GitHub request {id} failed: {error:#}");
                        this.action_error = Some(format!("{error:#}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn confirm(
        &self,
        message: &str,
        detail: Option<&str>,
        confirm_label: &str,
        on_confirm: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            message,
            detail,
            &[confirm_label, "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| on_confirm(this, window, cx))
                    .log_err();
            }
        })
        .detach();
    }

    fn add_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pull_request) = self.pull_request.clone() else {
            return;
        };
        let body = self.new_comment.read(cx).text(cx);
        if body.is_empty() {
            return;
        }
        let client = self.client.clone();
        self.run(
            "add-comment",
            Some(self.new_comment.clone()),
            async move { client.add_comment(&pull_request.id, &body).await },
            |this, (), window, cx| {
                this.new_comment
                    .update(cx, |editor, cx| editor.clear(window, cx));
            },
            window,
            cx,
        );
    }

    fn current_text(&self, target: &EditTarget) -> Option<SharedString> {
        let pull_request = self.pull_request.as_ref()?;
        match target {
            EditTarget::Body => Some(pull_request.body.clone()),
            EditTarget::Comment(id) => pull_request.timeline.iter().find_map(|item| match item {
                TimelineItem::Comment(comment) if &comment.id == id => Some(comment.body.clone()),
                _ => None,
            }),
        }
    }

    fn start_edit(&mut self, target: EditTarget, window: &mut Window, cx: &mut Context<Self>) {
        if self.edits.contains_key(&target) {
            return;
        }
        let Some(original) = self.current_text(&target) else {
            return;
        };
        let editor = cx.new(|cx| CommentEditor::new("Write in Markdown…", &original, window, cx));
        let subscription = cx.subscribe_in(&editor, window, {
            let target = target.clone();
            move |this, _, event, window, cx| match event {
                CommentEditorEvent::Submit => this.save_edit(target.clone(), window, cx),
                // Escape is too easy to press by accident to throw text away.
                CommentEditorEvent::Cancel => {
                    let is_unchanged = this
                        .edits
                        .get(&target)
                        .is_some_and(|edit| edit.editor.read(cx).text(cx) == edit.original.trim());
                    if is_unchanged {
                        this.cancel_edit(&target, cx);
                    }
                }
            }
        });
        editor.focus_handle(cx).focus(window, cx);
        self.edits.insert(
            target,
            Edit {
                editor,
                original,
                _subscription: subscription,
            },
        );
        cx.notify();
    }

    fn cancel_edit(&mut self, target: &EditTarget, cx: &mut Context<Self>) {
        self.edits.remove(target);
        cx.notify();
    }

    fn save_edit(&mut self, target: EditTarget, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(pull_request), Some(current)) =
            (self.pull_request.clone(), self.current_text(&target))
        else {
            return;
        };
        let Some(edit) = self.edits.get_mut(&target) else {
            return;
        };
        if edit.original != current {
            edit.original = current;
            self.action_error = Some(
                "The text was changed on GitHub while you were editing. Save again to replace it."
                    .into(),
            );
            cx.notify();
            return;
        }
        let editor = edit.editor.clone();
        let text = editor.read(cx).text(cx);
        if text.is_empty() && target != EditTarget::Body {
            return;
        }
        let client = self.client.clone();
        let saved_target = target.clone();
        self.run(
            "save-edit",
            Some(editor),
            async move {
                match &target {
                    EditTarget::Body => client.edit_body(&pull_request.id, &text).await,
                    EditTarget::Comment(id) => client.edit_comment(id, &text).await,
                }
            },
            move |this, (), _, cx| this.cancel_edit(&saved_target, cx),
            window,
            cx,
        );
    }

    fn submit_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pull_request) = self.pull_request.clone() else {
            return;
        };
        let body = self.review_text.read(cx).text(cx);
        let verdict = self.review_verdict;
        if review_problem(
            verdict,
            is_own(&pull_request),
            !body.is_empty(),
            pending_comment_count(&pull_request),
        )
        .is_some()
        {
            return;
        }
        let client = self.client.clone();
        self.run(
            "submit-review",
            Some(self.review_text.clone()),
            async move { client.submit_review(&pull_request, verdict, &body).await },
            |this, (), window, cx| {
                this.review_text
                    .update(cx, |editor, cx| editor.clear(window, cx));
                this.review_verdict = ReviewVerdict::Comment;
                this.review_menu.hide(cx);
            },
            window,
            cx,
        );
    }

    fn discard_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = self
            .pull_request
            .as_ref()
            .and_then(|pull_request| pull_request.pending_review.clone())
        else {
            return;
        };
        self.confirm(
            "Discard this review?",
            Some("All of its comments that are not submitted yet are deleted."),
            "Discard",
            move |this, window, cx| {
                let client = this.client.clone();
                this.run(
                    "discard-review",
                    None,
                    async move { client.discard_review(&review).await },
                    |this, (), _, cx| this.review_menu.hide(cx),
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    fn selected_merge_method(&self, pull_request: &PullRequest) -> MergeMethod {
        self.merge_method
            .filter(|method| pull_request.merge_methods.contains(method))
            .or_else(|| pull_request.merge_methods.first().copied())
            .unwrap_or(MergeMethod::Merge)
    }

    fn merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Kept for the request, so that only the commit shown now is merged.
        let Some(pull_request) = self.pull_request.clone() else {
            return;
        };
        let method = self.selected_merge_method(&pull_request);
        let action = if pull_request.has_merge_queue {
            "Add to Merge Queue"
        } else {
            merge_method_label(method)
        };
        let message = format!(
            "{action}: #{} into {}?",
            pull_request.summary.number, pull_request.base_ref
        );
        let detail = format!(
            "{}\nAt commit {}",
            pull_request.summary.title,
            short_sha(&pull_request.head_sha)
        );
        self.confirm(
            &message,
            Some(&detail),
            action,
            move |this, window, cx| {
                let client = this.client.clone();
                this.run(
                    "merge",
                    None,
                    async move { client.merge(&pull_request, method).await },
                    |_, outcome, _, _| match outcome {
                        MergeOutcome::Merged | MergeOutcome::Queued => {}
                    },
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    fn enable_auto_merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pull_request) = self.pull_request.clone() else {
            return;
        };
        let method = self.selected_merge_method(&pull_request);
        let message = format!(
            "Merge #{} into {} when it is ready?",
            pull_request.summary.number, pull_request.base_ref
        );
        self.confirm(
            &message,
            Some("GitHub merges it by itself once all requirements are met."),
            "Merge When Ready",
            move |this, window, cx| {
                let client = this.client.clone();
                this.run(
                    "auto-merge",
                    None,
                    async move { client.set_auto_merge(&pull_request, Some(method)).await },
                    |_, (), _, _| {},
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    fn disable_auto_merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pull_request) = self.pull_request.clone() else {
            return;
        };
        let client = self.client.clone();
        self.run(
            "auto-merge",
            None,
            async move { client.set_auto_merge(&pull_request, None).await },
            |_, (), _, _| {},
            window,
            cx,
        );
    }

    fn leave_merge_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pull_request) = self.pull_request.clone() else {
            return;
        };
        let client = self.client.clone();
        self.run(
            "leave-queue",
            None,
            async move { client.leave_merge_queue(&pull_request.id).await },
            |_, (), _, _| {},
            window,
            cx,
        );
    }

    fn update_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pull_request) = self.pull_request.clone() else {
            return;
        };
        let client = self.client.clone();
        self.run(
            "update-branch",
            None,
            async move { client.update_branch(&pull_request).await },
            |_, (), _, _| {},
            window,
            cx,
        );
    }

    fn set_draft(&mut self, draft: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pull_request) = self.pull_request.clone() else {
            return;
        };
        let client = self.client.clone();
        self.run(
            "set-draft",
            None,
            async move { client.set_draft(&pull_request.id, draft).await },
            |_, (), _, _| {},
            window,
            cx,
        );
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let message = format!("Close #{} without merging?", self.number);
        self.confirm(
            &message,
            Some("It can be opened again later."),
            "Close Pull Request",
            |this, window, cx| this.set_open(false, window, cx),
            window,
            cx,
        );
    }

    fn set_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pull_request) = self.pull_request.clone() else {
            return;
        };
        let client = self.client.clone();
        self.run(
            "set-open",
            None,
            async move { client.set_open(&pull_request.id, open).await },
            |_, (), _, _| {},
            window,
            cx,
        );
    }

    fn check_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let directory = self.repository.read(cx).work_directory_abs_path.clone();
        let client = self.client.clone();
        let number = self.number;
        self.run(
            "check-out",
            None,
            async move { github::checkout(&directory, &client, number).await },
            |_, (), _, _| {},
            window,
            cx,
        );
    }

    fn is_checked_out(&self, pull_request: &PullRequest, cx: &App) -> bool {
        let repository = self.repository.read(cx);
        self.client.is_checked_out(
            pull_request,
            repository.branch.as_ref().map(|branch| branch.name()),
            repository
                .head_commit
                .as_ref()
                .map(|commit| commit.sha.as_ref()),
        )
    }

    fn head_label(&self, pull_request: &PullRequest) -> SharedString {
        match &pull_request.summary.head_owner {
            Some(owner) if owner != &self.client.repository().owner => {
                format!("{owner}:{}", pull_request.summary.head_ref).into()
            }
            _ => pull_request.summary.head_ref.clone(),
        }
    }

    fn review_with_claude(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pull_request) = &self.pull_request else {
            return;
        };
        let repository = self.client.repository();
        let prompt = review_prompt(
            &format!("{}/{}", repository.owner, repository.name),
            pull_request,
            &self.head_label(pull_request),
        );
        open_in_claude(prompt, window, cx);
    }

    fn action_button(&self, id: &'static str, label: impl Into<SharedString>) -> Button {
        Button::new(id, label)
            .style(ButtonStyle::Outlined)
            .label_size(LabelSize::Small)
            .loading(self.running == Some(id))
            .disabled(self.running.is_some())
    }

    fn render_header(
        &self,
        pull_request: &PullRequest,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let summary = &pull_request.summary;
        let is_checked_out = self.is_checked_out(pull_request, cx);
        let url = pull_request.url.clone();
        v_flex()
            .flex_none()
            .px_4()
            .pt_3()
            .pb_2()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_baseline()
                    .child(
                        div().min_w_0().child(
                            Label::new(summary.title.clone())
                                .size(LabelSize::Large)
                                .weight(FontWeight::SEMIBOLD),
                        ),
                    )
                    .child(
                        Label::new(format!("#{}", summary.number))
                            .size(LabelSize::Large)
                            .color(Color::Muted),
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_wrap()
                            .gap_1p5()
                            .child(state_chip(summary.state))
                            .child(Label::new(summary.author.clone()).size(LabelSize::Small))
                            .child(muted("into"))
                            .child(branch_label(pull_request.base_ref.clone(), cx))
                            .child(muted("from"))
                            .child(branch_label(self.head_label(pull_request), cx))
                            .child(
                                Label::new(format!("+{}", pull_request.additions))
                                    .size(LabelSize::Small)
                                    .color(Color::Created),
                            )
                            .child(
                                Label::new(format!("−{}", pull_request.deletions))
                                    .size(LabelSize::Small)
                                    .color(Color::Deleted),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_1()
                            .child(
                                IconButton::new("reload", IconName::RotateCw)
                                    .icon_size(IconSize::Small)
                                    .disabled(self.is_loading)
                                    .tooltip(Tooltip::text("Refresh"))
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.reload(window, cx)),
                                    ),
                            )
                            .child(if is_checked_out {
                                self.action_button("check-out", "Checked Out")
                                    .disabled(true)
                                    .start_icon(small_icon(IconName::Check))
                            } else {
                                self.action_button("check-out", "Check Out")
                                    .start_icon(small_icon(IconName::GitBranch))
                                    .tooltip(Tooltip::text(
                                        "Switch this project to the pull request's branch",
                                    ))
                                    .on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.check_out(window, cx)
                                        }),
                                    )
                            })
                            .child(
                                Button::new("review-with-claude", "Review with Claude")
                                    .style(ButtonStyle::Outlined)
                                    .label_size(LabelSize::Small)
                                    .start_icon(small_icon(IconName::AiClaude))
                                    .tooltip(Tooltip::text(
                                        "Opens a chat. Nothing is sent until you press Enter",
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.review_with_claude(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("open-on-github", "GitHub")
                                    .style(ButtonStyle::Outlined)
                                    .label_size(LabelSize::Small)
                                    .start_icon(small_icon(IconName::ArrowUpRight))
                                    .on_click(move |_, _, cx| open_web_url(&url, cx)),
                            ),
                    ),
            )
    }

    fn render_tabs(
        &self,
        pull_request: &PullRequest,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let comment_count = pull_request
            .timeline
            .iter()
            .filter(|item| matches!(item, TimelineItem::Comment(_)))
            .count()
            + submitted_threads(pull_request).count();
        let tabs = [
            (ViewTab::Conversation, "Conversation", comment_count),
            (ViewTab::Files, "Files", pull_request.files.len()),
            (ViewTab::Commits, "Commits", pull_request.commits.len()),
            (ViewTab::Checks, "Checks", pull_request.checks.len()),
        ];
        let viewed = pull_request
            .files
            .iter()
            .filter(|file| file.is_viewed)
            .count();
        h_flex()
            .flex_none()
            .flex_wrap()
            .px_3()
            .pb_1p5()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .children(tabs.map(|(tab, name, count)| {
                Button::new(name, format!("{name} {count}"))
                    .label_size(LabelSize::Small)
                    .toggle_state(self.active_tab == tab)
                    .selected_style(ButtonStyle::Filled)
                    .selected_label_color(Color::Default)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.select_tab(tab, window, cx)),
                    )
            }))
            .child(div().flex_1())
            .when(self.active_tab == ViewTab::Files, |this| {
                this.child(muted(format!(
                    "{viewed} of {} viewed",
                    pull_request.files.len()
                )))
            })
            .when(is_open(pull_request), |this| {
                this.child(self.render_review_button(pull_request, cx))
            })
    }

    fn render_review_button(
        &self,
        pull_request: &PullRequest,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let pending = pending_comment_count(pull_request);
        let label = if pending > 0 {
            format!("Finish Review ({pending})")
        } else {
            "Finish Review".to_string()
        };
        let view = cx.entity();
        PopoverMenu::new("finish-review-menu")
            .anchor(Anchor::TopRight)
            .with_handle(self.review_menu.clone())
            .menu(move |_, cx| {
                let view = view.clone();
                Some(cx.new(|cx| ReviewForm::new(&view, cx)))
            })
            .trigger(
                Button::new("finish-review", label)
                    .label_size(LabelSize::Small)
                    .style(ButtonStyle::Tinted(TintColor::Accent))
                    .end_icon(small_icon(IconName::ChevronDown)),
            )
    }

    fn render_review_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(pull_request) = &self.pull_request else {
            return Empty.into_any_element();
        };
        let is_own = is_own(pull_request);
        let pending = pending_comment_count(pull_request);
        let problem = review_problem(
            self.review_verdict,
            is_own,
            !self.review_text.read(cx).text(cx).is_empty(),
            pending,
        );
        let verdicts = [
            (ReviewVerdict::Comment, "verdict-comment", "Comment"),
            (ReviewVerdict::Approve, "verdict-approve", "Approve"),
            (
                ReviewVerdict::RequestChanges,
                "verdict-changes",
                "Request Changes",
            ),
        ];
        v_flex()
            .w(rems(24.))
            .p_3()
            .gap_2()
            .elevation_2(cx)
            .child(Label::new("Finish Review").weight(FontWeight::SEMIBOLD))
            .child(self.review_text.clone())
            .child(
                v_flex()
                    .items_start()
                    .children(verdicts.map(|(verdict, id, label)| {
                        let is_selected = self.review_verdict == verdict;
                        Button::new(id, label)
                            .label_size(LabelSize::Small)
                            .start_icon(
                                Icon::new(if is_selected {
                                    IconName::Check
                                } else {
                                    IconName::Circle
                                })
                                .size(IconSize::Small)
                                .color(if is_selected {
                                    Color::Accent
                                } else {
                                    Color::Muted
                                }),
                            )
                            .toggle_state(is_selected)
                            .disabled(
                                self.running.is_some()
                                    || (is_own && verdict != ReviewVerdict::Comment),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.review_verdict = verdict;
                                cx.notify();
                            }))
                    })),
            )
            .when(is_own, |this| {
                this.child(muted(
                    "GitHub doesn't let you approve your own pull request.",
                ))
            })
            .when_some(self.action_error.clone(), |this, error| {
                this.child(Label::new(error).size(LabelSize::Small).color(Color::Error))
            })
            .child(
                h_flex()
                    .gap_1()
                    .child(muted(match pending {
                        0 => "No pending comments".to_string(),
                        1 => "1 pending comment".to_string(),
                        count => format!("{count} pending comments"),
                    }))
                    .child(div().flex_1())
                    .when(pull_request.pending_review.is_some(), |this| {
                        this.child(self.action_button("discard-review", "Discard").on_click(
                            cx.listener(|this, _, window, cx| this.discard_review(window, cx)),
                        ))
                    })
                    .child({
                        let button = self
                            .action_button("submit-review", "Submit")
                            .style(ButtonStyle::Tinted(TintColor::Accent))
                            .disabled(self.running.is_some() || problem.is_some())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.submit_review(window, cx)),
                            );
                        match problem {
                            Some(problem) => button.tooltip(Tooltip::text(problem)),
                            None => button,
                        }
                    }),
            )
            .into_any_element()
    }

    fn render_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (Some(pull_request), Some(row)) =
            (self.pull_request.clone(), self.rows.get(index).copied())
        else {
            return Empty.into_any_element();
        };
        let content = match row {
            Row::Description => self.render_description(&pull_request, window, cx),
            Row::Details => h_flex()
                .w_full()
                .flex_wrap()
                .items_start()
                .gap_x_6()
                .gap_y_3()
                .children(self.render_details(&pull_request, cx))
                .into_any_element(),
            Row::Timeline(index) => match pull_request.timeline.get(index) {
                Some(item) => self.render_timeline_item(index, item, window, cx),
                None => Empty.into_any_element(),
            },
            Row::Threads => self.render_threads(&pull_request, cx),
            Row::Merge => self.render_merge_box(&pull_request, cx),
            Row::NewComment => self.render_new_comment(&pull_request, cx),
        };
        div()
            .w_full()
            .px_4()
            .pb_3()
            .when(index == 0, |this| this.pt_3())
            .child(content)
            .into_any_element()
    }

    fn render_markdown(
        &self,
        key: &SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<markdown::MarkdownElement> {
        let markdown = self.markdown.get(key)?.clone();
        Some(comment_markdown(markdown, window, cx))
    }

    fn render_edit(&self, target: &EditTarget, cx: &mut Context<Self>) -> Option<AnyElement> {
        let edit = self.edits.get(target)?;
        let cancel_target = target.clone();
        let save_target = target.clone();
        Some(
            v_flex()
                .gap_2()
                .child(edit.editor.clone())
                .child(
                    h_flex()
                        .gap_1()
                        .justify_end()
                        .child(
                            Button::new("cancel-edit", "Cancel")
                                .label_size(LabelSize::Small)
                                .disabled(self.running.is_some())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.cancel_edit(&cancel_target, cx)
                                })),
                        )
                        .child(
                            self.action_button("save-edit", "Save")
                                .style(ButtonStyle::Tinted(TintColor::Accent))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.save_edit(save_target.clone(), window, cx)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_edit_button(
        &self,
        target: EditTarget,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        IconButton::new("edit", IconName::Pencil)
            .icon_size(IconSize::Small)
            .icon_color(Color::Muted)
            .tooltip(Tooltip::text("Edit"))
            .on_click(
                cx.listener(move |this, _, window, cx| this.start_edit(target.clone(), window, cx)),
            )
    }

    fn render_description(
        &self,
        pull_request: &PullRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target = EditTarget::Body;
        let edit = self.render_edit(&target, cx);
        let can_edit = pull_request.viewer_can_update && edit.is_none();
        let body = match edit {
            Some(edit) => edit,
            None if pull_request.body.trim().is_empty() => {
                muted("No description").into_any_element()
            }
            None => self
                .render_markdown(&body_key(), window, cx)
                .map_or_else(|| Empty.into_any_element(), |body| body.into_any_element()),
        };
        card(cx)
            .id("description")
            .child(
                card_header(cx)
                    .child(avatar(&pull_request.summary.author))
                    .child(Label::new(pull_request.summary.author.clone()).size(LabelSize::Small))
                    .child(muted(format!(
                        "opened {}",
                        relative_time(pull_request.created_at)
                    )))
                    .child(div().flex_1())
                    .when(can_edit, |this| {
                        this.child(self.render_edit_button(target, cx))
                    }),
            )
            .child(div().p_3().child(body))
            .into_any_element()
    }

    fn render_timeline_item(
        &self,
        index: usize,
        item: &TimelineItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match item {
            TimelineItem::Comment(comment) => {
                let target = EditTarget::Comment(comment.id.clone());
                let edit = self.render_edit(&target, cx);
                let can_edit = comment.can_edit && edit.is_none();
                let body = edit.or_else(|| {
                    self.render_markdown(&comment.id, window, cx)
                        .map(|body| body.into_any_element())
                });
                card(cx)
                    .id(("comment", index))
                    .child(
                        card_header(cx)
                            .child(avatar(&comment.author))
                            .child(Label::new(comment.author.clone()).size(LabelSize::Small))
                            .child(muted(relative_time(comment.created_at)))
                            .child(div().flex_1())
                            .when(can_edit, |this| {
                                this.child(self.render_edit_button(target, cx))
                            }),
                    )
                    .child(div().p_3().children(body))
                    .into_any_element()
            }
            TimelineItem::Review {
                author,
                state,
                submitted_at,
                ..
            } => {
                let body = self.render_markdown(&review_key(index), window, cx);
                let header = h_flex()
                    .gap_2()
                    .child(avatar(author))
                    .child(Label::new(author.clone()).size(LabelSize::Small))
                    .child(muted(format!("reviewed {}", relative_time(*submitted_at))))
                    .child(div().flex_1())
                    .child(review_chip(*state));
                match body {
                    Some(body) => card(cx)
                        .id(("review", index))
                        .child(card_header(cx).child(header.w_full()))
                        .child(div().p_3().child(body))
                        .into_any_element(),
                    None => header.px_3().into_any_element(),
                }
            }
            TimelineItem::Commit(commit) => h_flex()
                .px_3()
                .gap_2()
                .child(
                    Icon::new(IconName::GitCommit)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .child(muted(format!("{} pushed", commit.author)))
                .child(
                    Label::new(short_sha(&commit.sha))
                        .size(LabelSize::Small)
                        .color(Color::Accent)
                        .buffer_font(cx),
                )
                .child(
                    div().min_w_0().flex_1().child(
                        Label::new(commit.subject.clone())
                            .size(LabelSize::Small)
                            .truncate(),
                    ),
                )
                .child(muted(relative_time(commit.committed_at)))
                .into_any_element(),
        }
    }

    fn render_threads(&self, pull_request: &PullRequest, cx: &mut Context<Self>) -> AnyElement {
        let unresolved = submitted_threads(pull_request)
            .filter(|thread| !thread.is_resolved)
            .count();
        card(cx)
            .child(
                card_header(cx)
                    .child(Label::new("Comments on the Code").size(LabelSize::Small))
                    .child(div().flex_1())
                    .child(muted(match unresolved {
                        0 => "All resolved".to_string(),
                        count => format!("{count} unresolved"),
                    })),
            )
            .children(
                submitted_threads(pull_request)
                    .enumerate()
                    .map(|(index, thread)| {
                        let path = thread.path.clone();
                        // Files are scrolled by the lines of the head version.
                        let line = thread.line.filter(|_| thread.side == DiffSide::Right);
                        let location = match thread.line {
                            Some(line) => format!("{path}:{line}"),
                            None => path.to_string(),
                        };
                        let comment = thread.comments.first();
                        h_flex()
                            .id(("thread", index))
                            .px_3()
                            .py_1p5()
                            .gap_2()
                            .cursor_pointer()
                            .hover(|style| style.bg(cx.theme().colors().element_hover))
                            .child(if thread.is_resolved {
                                Icon::new(IconName::Check)
                                    .size(IconSize::Small)
                                    .color(Color::Success)
                            } else {
                                Icon::new(IconName::Chat)
                                    .size(IconSize::Small)
                                    .color(Color::Muted)
                            })
                            .child(
                                Label::new(location)
                                    .size(LabelSize::Small)
                                    .color(Color::Accent)
                                    .buffer_font(cx),
                            )
                            .children(comment.map(|comment| {
                                div().min_w_0().flex_1().child(
                                    Label::new(format!(
                                        "{}: {}",
                                        comment.author,
                                        first_line(&comment.body)
                                    ))
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate(),
                                )
                            }))
                            .when(thread.is_outdated, |this| this.child(muted("Outdated")))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.reveal_thread(path.clone(), line, window, cx)
                            }))
                    }),
            )
            .into_any_element()
    }

    fn render_merge_box(&self, pull_request: &PullRequest, cx: &mut Context<Self>) -> AnyElement {
        let state = pull_request.summary.state;
        if state == PullRequestState::Merged {
            return card(cx)
                .child(
                    h_flex()
                        .p_3()
                        .gap_2()
                        .child(
                            Icon::new(IconName::PullRequest)
                                .size(IconSize::Small)
                                .color(Color::Accent),
                        )
                        .child(Label::new("This pull request is merged").size(LabelSize::Small)),
                )
                .into_any_element();
        }
        if state == PullRequestState::Closed {
            return card(cx)
                .child(
                    h_flex()
                        .p_3()
                        .gap_2()
                        .child(Label::new("This pull request is closed").size(LabelSize::Small))
                        .child(div().flex_1())
                        .when(pull_request.viewer_can_update, |this| {
                            this.child(self.action_button("set-open", "Reopen").on_click(
                                cx.listener(|this, _, window, cx| this.set_open(true, window, cx)),
                            ))
                        }),
                )
                .into_any_element();
        }

        let (check_state, check_text) = checks_summary(&pull_request.checks);
        let problem = merge_problem(pull_request);
        card(cx)
            .child(
                card_header(cx)
                    .child(check_icon(check_state))
                    .child(Label::new(check_text).size(LabelSize::Small))
                    .child(div().flex_1())
                    .when(!pull_request.checks.is_empty(), |this| {
                        this.child(
                            Button::new("show-checks", "Show")
                                .label_size(LabelSize::Small)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.select_tab(ViewTab::Checks, window, cx)
                                })),
                        )
                    }),
            )
            .child(
                card_header(cx)
                    .child(match (pull_request.merge_status, problem) {
                        (MergeStatus::Unknown, _) => Icon::new(IconName::LoadCircle)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                        (_, Some(_)) => Icon::new(IconName::Warning)
                            .size(IconSize::Small)
                            .color(Color::Warning),
                        (_, None) => Icon::new(IconName::Check)
                            .size(IconSize::Small)
                            .color(Color::Success),
                    })
                    .child(
                        Label::new(if pull_request.is_in_merge_queue {
                            "In the merge queue"
                        } else if pull_request.auto_merge_enabled {
                            "GitHub merges this when all requirements are met"
                        } else {
                            problem.unwrap_or("Ready to merge")
                        })
                        .size(LabelSize::Small),
                    ),
            )
            .when(
                pull_request.viewer_can_merge || pull_request.viewer_can_update,
                |this| this.child(self.render_merge_buttons(pull_request, problem, cx)),
            )
            .into_any_element()
    }

    fn render_merge_buttons(
        &self,
        pull_request: &PullRequest,
        problem: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let method = self.selected_merge_method(pull_request);
        let is_draft = pull_request.summary.state == PullRequestState::Draft;
        let can_change = pull_request.viewer_can_merge;
        let is_waiting = pull_request.is_in_merge_queue || pull_request.auto_merge_enabled;
        let show_merge = can_change && !is_draft && !is_waiting;
        let show_auto_merge = show_merge
            && pull_request.auto_merge_allowed
            && matches!(
                pull_request.merge_status,
                MergeStatus::Blocked | MergeStatus::BehindBase
            );
        let methods = pull_request.merge_methods.clone();
        let view = cx.weak_entity();

        h_flex()
            .p_2()
            .gap_1p5()
            .flex_wrap()
            .when(show_merge, |this| {
                let label = if pull_request.has_merge_queue {
                    "Add to Merge Queue"
                } else {
                    merge_method_label(method)
                };
                this.child({
                    let button = self
                        .action_button("merge", label)
                        .style(ButtonStyle::Tinted(TintColor::Accent))
                        .disabled(self.running.is_some() || problem.is_some())
                        .on_click(cx.listener(|this, _, window, cx| this.merge(window, cx)));
                    match problem {
                        Some(problem) => button.tooltip(Tooltip::text(problem)),
                        None => button,
                    }
                })
                // The queue has its own method.
                .when(
                    !pull_request.has_merge_queue && methods.len() > 1,
                    |this| {
                        this.child(
                            PopoverMenu::new("merge-method-menu")
                                .anchor(Anchor::TopLeft)
                                .menu(move |window, cx| {
                                    let methods = methods.clone();
                                    let view = view.clone();
                                    Some(ContextMenu::build(window, cx, move |menu, _, _| {
                                        methods.into_iter().fold(menu, |menu, option| {
                                            let view = view.clone();
                                            menu.toggleable_entry(
                                                merge_method_label(option),
                                                option == method,
                                                IconPosition::Start,
                                                None,
                                                move |_, cx| {
                                                    view.update(cx, |view, cx| {
                                                        view.merge_method = Some(option);
                                                        cx.notify();
                                                    })
                                                    .log_err();
                                                },
                                            )
                                        })
                                    }))
                                })
                                .trigger(
                                    IconButton::new("merge-method", IconName::ChevronDown)
                                        .icon_size(IconSize::Small)
                                        .disabled(self.running.is_some()),
                                ),
                        )
                    },
                )
            })
            .when(show_auto_merge, |this| {
                this.child(
                    self.action_button("auto-merge", "Merge When Ready")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.enable_auto_merge(window, cx)),
                        ),
                )
            })
            .when(can_change && pull_request.auto_merge_enabled, |this| {
                this.child(
                    self.action_button("auto-merge", "Cancel Merge When Ready")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.disable_auto_merge(window, cx)),
                        ),
                )
            })
            .when(can_change && pull_request.is_in_merge_queue, |this| {
                this.child(
                    self.action_button("leave-queue", "Leave Merge Queue")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.leave_merge_queue(window, cx)),
                        ),
                )
            })
            .when(
                pull_request.merge_status == MergeStatus::BehindBase
                    && (pull_request.viewer_can_update || can_change),
                |this| {
                    this.child(
                        self.action_button("update-branch", "Update Branch")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.update_branch(window, cx)),
                            ),
                    )
                },
            )
            .child(div().flex_1())
            .when(pull_request.viewer_can_update, |this| {
                this.child(
                    self.action_button(
                        "set-draft",
                        if is_draft {
                            "Ready for Review"
                        } else {
                            "Convert to Draft"
                        },
                    )
                    .on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.set_draft(!is_draft, window, cx)
                        }),
                    ),
                )
            })
    }

    fn render_new_comment(&self, pull_request: &PullRequest, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap_2()
            .child(self.new_comment.clone())
            .child(
                h_flex()
                    .gap_1()
                    .justify_end()
                    .when(
                        is_open(pull_request) && pull_request.viewer_can_update,
                        |this| {
                            this.child(
                                self.action_button("set-open", "Close Pull Request")
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.close(window, cx)),
                                    ),
                            )
                        },
                    )
                    .child(
                        self.action_button("add-comment", "Comment")
                            .style(ButtonStyle::Tinted(TintColor::Accent))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_comment(window, cx)),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_sidebar(
        &self,
        pull_request: &PullRequest,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        v_flex()
            .id("pull-request-sidebar")
            .w(rems(16.))
            .h_full()
            .flex_none()
            .p_3()
            .gap_4()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(cx.theme().colors().border)
            .children(self.render_details(pull_request, cx))
    }

    fn render_details(&self, pull_request: &PullRequest, cx: &mut Context<Self>) -> Vec<Div> {
        let jira_key = ProjectSettings::get_global(cx)
            .git
            .jira_url
            .as_ref()
            .and_then(|_| {
                jira_key(&pull_request.summary.title)
                    .or_else(|| jira_key(&pull_request.summary.head_ref))
            })
            .map(SharedString::from);
        let mut sections = vec![
            sidebar_section("Reviewers")
                .when(pull_request.reviewers.is_empty(), |this| {
                    this.child(muted("None"))
                })
                .children(pull_request.reviewers.iter().map(|reviewer| {
                    h_flex()
                        .gap_2()
                        .child(if reviewer.is_team {
                            small_icon(IconName::Person).into_any_element()
                        } else {
                            avatar(&reviewer.name).into_any_element()
                        })
                        .child(
                            div().min_w_0().flex_1().child(
                                Label::new(reviewer.name.clone())
                                    .size(LabelSize::Small)
                                    .truncate(),
                            ),
                        )
                        .child(reviewer_icon(reviewer.state))
                })),
            sidebar_section("Assignees")
                .when(pull_request.assignees.is_empty(), |this| {
                    this.child(muted("None"))
                })
                .children(pull_request.assignees.iter().map(|assignee| {
                    h_flex()
                        .gap_2()
                        .child(avatar(assignee))
                        .child(Label::new(assignee.clone()).size(LabelSize::Small))
                })),
        ];
        if !pull_request.summary.labels.is_empty() {
            sections.push(
                sidebar_section("Labels").child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .children(pull_request.summary.labels.iter().cloned().map(Chip::new)),
                ),
            );
        }
        if let Some(key) = jira_key {
            sections.push(
                sidebar_section("Jira Issue").items_start().child(
                    Button::new("jira-issue", key.clone())
                        .label_size(LabelSize::Small)
                        .color(Color::Accent)
                        .start_icon(small_icon(IconName::Jira))
                        .tooltip(Tooltip::text("Open Issue"))
                        .on_click(move |_, window, cx| {
                            window.dispatch_action(Box::new(OpenIssue { key: key.clone() }), cx)
                        }),
                ),
            );
        }
        sections
    }

    fn render_conversation(
        &self,
        pull_request: &PullRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .size_full()
            .items_start()
            .child(
                div()
                    .id("conversation")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(
                        list(self.list_state.clone(), cx.processor(Self::render_row)).size_full(),
                    )
                    .vertical_scrollbar_for(&self.list_state, window, cx),
            )
            .when(self.has_room_for_sidebar, |this| {
                this.child(self.render_sidebar(pull_request, cx))
            })
            .into_any_element()
    }

    fn render_commit(
        &self,
        index: usize,
        commit: &CommitSummary,
        pull_request: &PullRequest,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let url = format!("{}/commits/{}", pull_request.url, commit.sha);
        h_flex()
            .id(("commit", index))
            .px_4()
            .py_1p5()
            .gap_2()
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().colors().element_hover))
            .tooltip(Tooltip::text("Open on GitHub"))
            .on_click(move |_, _, cx| open_web_url(&url, cx))
            .child(avatar(&commit.author))
            .child(
                Label::new(short_sha(&commit.sha))
                    .size(LabelSize::Small)
                    .color(Color::Accent)
                    .buffer_font(cx),
            )
            .child(
                div().min_w_0().flex_1().child(
                    Label::new(commit.subject.clone())
                        .size(LabelSize::Small)
                        .truncate(),
                ),
            )
            .child(muted(format!(
                "{}, {}",
                commit.author,
                relative_time(commit.committed_at)
            )))
    }

    fn render_commits(
        &self,
        pull_request: &PullRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Newest first, like in the Git panel.
        let commits = pull_request
            .commits
            .iter()
            .enumerate()
            .rev()
            .map(|(index, commit)| self.render_commit(index, commit, pull_request, cx))
            .collect::<Vec<_>>();
        v_flex()
            .id("commits")
            .size_full()
            .py_2()
            .overflow_y_scroll()
            .track_scroll(&self.commits_scroll_handle)
            .children(commits)
            .vertical_scrollbar_for(&self.commits_scroll_handle, window, cx)
            .into_any_element()
    }

    fn render_checks(
        &self,
        pull_request: &PullRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .id("checks")
            .size_full()
            .py_2()
            .overflow_y_scroll()
            .track_scroll(&self.checks_scroll_handle)
            .when(pull_request.checks.is_empty(), |this| {
                this.child(div().px_4().child(muted("This pull request has no checks")))
            })
            .children(
                pull_request
                    .checks
                    .iter()
                    .enumerate()
                    .map(|(index, check)| {
                        h_flex()
                            .id(("check", index))
                            .px_4()
                            .py_1p5()
                            .gap_2()
                            .child(check_icon(Some(check.state)))
                            .child(Label::new(check.name.clone()).size(LabelSize::Small))
                            .child(
                                div().min_w_0().flex_1().children(
                                    check
                                        .description
                                        .clone()
                                        .map(|description| muted(description).truncate()),
                                ),
                            )
                            .when_some(check.url.clone(), |this, url| {
                                this.cursor_pointer()
                                    .hover(|style| style.bg(cx.theme().colors().element_hover))
                                    .tooltip(Tooltip::text("Open the details in the browser"))
                                    .on_click(move |_, _, cx| open_web_url(&url, cx))
                            })
                    }),
            )
            .vertical_scrollbar_for(&self.checks_scroll_handle, window, cx)
            .into_any_element()
    }

    fn render_errors(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut errors = Vec::new();
        if let Some(error) = self.load_error.clone() {
            errors.push(
                Callout::new()
                    .severity(Severity::Error)
                    .icon(IconName::Warning)
                    .title(error)
                    .actions_slot(
                        Button::new("retry", "Try Again")
                            .label_size(LabelSize::Small)
                            .disabled(self.is_loading)
                            .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
                    )
                    .into_any_element(),
            );
        }
        if let Some(error) = self.action_error.clone() {
            errors.push(
                Callout::new()
                    .severity(Severity::Error)
                    .icon(IconName::Warning)
                    .title(error)
                    .dismiss_action(
                        IconButton::new("dismiss-error", IconName::Close)
                            .icon_size(IconSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.action_error = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        errors
    }

    /// Measures the tab, because it can be narrow in a wide window.
    fn render_width_probe(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = cx.weak_entity();
        let had_room = self.has_room_for_sidebar;
        canvas(
            move |bounds, _, cx| {
                let has_room = bounds.size.width >= SIDEBAR_MIN_VIEW_WIDTH;
                if has_room != had_room {
                    cx.defer(move |cx| {
                        view.update(cx, |view, cx| {
                            view.has_room_for_sidebar = has_room;
                            match view.pull_request.clone() {
                                Some(pull_request) => view.update_rows(&pull_request),
                                None => view.list_state.remeasure(),
                            }
                            if let Some(files) = &view.files {
                                files.update(cx, |files, cx| files.set_narrow(!has_room, cx));
                            }
                            cx.notify();
                        })
                        .ok();
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    }
}

impl EventEmitter<PullRequestViewEvent> for PullRequestView {}

impl Focusable for PullRequestView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for PullRequestView {
    type Event = PullRequestViewEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        let title = util::truncate_and_trailoff(&self.title, 30);
        format!("#{} {title}", self.number).into()
    }

    fn tab_tooltip_text(&self, _cx: &App) -> Option<SharedString> {
        let repository = self.client.repository();
        Some(
            format!(
                "{}/{}#{} {}",
                repository.owner, repository.name, self.number, self.title
            )
            .into(),
        )
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        let color = self
            .pull_request
            .as_ref()
            .map_or(Color::Muted, |pull_request| {
                state_color(pull_request.summary.state)
            });
        Some(Icon::new(IconName::PullRequest).color(color))
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            PullRequestViewEvent::TitleChanged => f(ItemEvent::UpdateTab),
        }
    }

    fn show_toolbar(&self) -> bool {
        false
    }
}

impl Render for PullRequestView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let errors = self.render_errors(cx);
        let content = match self.pull_request.clone() {
            Some(pull_request) => {
                let body = match self.active_tab {
                    ViewTab::Conversation => self.render_conversation(&pull_request, window, cx),
                    ViewTab::Files => match self.files.clone() {
                        Some(files) => files.into_any_element(),
                        None => Empty.into_any_element(),
                    },
                    ViewTab::Commits => self.render_commits(&pull_request, window, cx),
                    ViewTab::Checks => self.render_checks(&pull_request, window, cx),
                };
                v_flex()
                    .size_full()
                    .child(self.render_header(&pull_request, cx))
                    .child(self.render_tabs(&pull_request, cx))
                    .children(errors)
                    .child(div().flex_1().min_h_0().w_full().child(body))
            }
            None => v_flex()
                .size_full()
                .children(errors)
                .when(self.is_loading, |this| {
                    this.items_center()
                        .justify_center()
                        .child(LoadingLabel::new("Loading pull request"))
                }),
        };
        div()
            .key_context("PullRequest")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .child(self.render_width_probe(cx))
            .child(content)
    }
}

/// The popover of "Finish Review". Its state lives in the tab, so closing it
/// keeps what was typed.
struct ReviewForm {
    view: WeakEntity<PullRequestView>,
    focus_handle: FocusHandle,
    _subscription: Subscription,
}

impl ReviewForm {
    fn new(view: &Entity<PullRequestView>, cx: &mut Context<Self>) -> Self {
        Self {
            view: view.downgrade(),
            focus_handle: view.read(cx).review_text.focus_handle(cx),
            _subscription: cx.observe(view, |_, _, cx| cx.notify()),
        }
    }
}

impl EventEmitter<DismissEvent> for ReviewForm {}

impl Focusable for ReviewForm {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ReviewForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.view
            .update(cx, |view, cx| view.render_review_form(cx))
            .unwrap_or_else(|_| Empty.into_any_element())
    }
}

fn body_key() -> SharedString {
    "body".into()
}

fn review_key(index: usize) -> SharedString {
    format!("review-{index}").into()
}

fn is_open(pull_request: &PullRequest) -> bool {
    matches!(
        pull_request.summary.state,
        PullRequestState::Open | PullRequestState::Draft
    )
}

fn is_own(pull_request: &PullRequest) -> bool {
    pull_request.summary.author == pull_request.viewer
}

fn submitted_threads(pull_request: &PullRequest) -> impl Iterator<Item = &ReviewThread> {
    pull_request.threads.iter().filter(|thread| {
        thread
            .comments
            .first()
            .is_some_and(|comment| !comment.is_pending)
    })
}

fn pending_comment_count(pull_request: &PullRequest) -> usize {
    pull_request
        .threads
        .iter()
        .flat_map(|thread| &thread.comments)
        .filter(|comment| comment.is_pending)
        .count()
}

/// Why a review can't be submitted like this.
fn review_problem(
    verdict: ReviewVerdict,
    is_own: bool,
    has_text: bool,
    pending_comments: usize,
) -> Option<&'static str> {
    match verdict {
        ReviewVerdict::Approve if is_own => Some("You can't approve your own pull request"),
        ReviewVerdict::RequestChanges if is_own => {
            Some("You can't request changes on your own pull request")
        }
        ReviewVerdict::Approve => None,
        ReviewVerdict::Comment | ReviewVerdict::RequestChanges => {
            (!has_text && pending_comments == 0).then_some("Write a comment first")
        }
    }
}

/// Why the pull request can't be merged right now.
fn merge_problem(pull_request: &PullRequest) -> Option<&'static str> {
    if !pull_request.viewer_can_merge {
        return Some("You don't have permission to merge in this repository");
    }
    merge_status_problem(pull_request.merge_status, pull_request.has_merge_queue)
}

fn merge_status_problem(status: MergeStatus, has_merge_queue: bool) -> Option<&'static str> {
    match status {
        MergeStatus::Ready => None,
        // The queue updates the branch by itself.
        MergeStatus::BehindBase if has_merge_queue => None,
        MergeStatus::BehindBase => Some("The branch is behind its base and has to be updated"),
        MergeStatus::Unknown => Some("GitHub is still checking whether this can be merged"),
        MergeStatus::Blocked => Some("Required reviews or checks are missing"),
        MergeStatus::Conflicts => Some("There are conflicts with the base branch"),
        MergeStatus::Draft => Some("This is still a draft"),
    }
}

fn merge_method_label(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => "Merge",
        MergeMethod::Squash => "Squash and Merge",
        MergeMethod::Rebase => "Rebase and Merge",
    }
}

fn checks_summary(checks: &[Check]) -> (Option<CheckState>, String) {
    let count = |state| checks.iter().filter(|check| check.state == state).count();
    let failed = count(CheckState::Failed);
    let pending = count(CheckState::Pending);
    if checks.is_empty() {
        (None, "No checks".to_string())
    } else if failed > 0 {
        (
            Some(CheckState::Failed),
            format!("{failed} of {} checks failed", checks.len()),
        )
    } else if pending > 0 {
        (
            Some(CheckState::Pending),
            format!("{pending} of {} checks still running", checks.len()),
        )
    } else if checks.len() == 1 {
        (Some(CheckState::Passed), "The check passed".to_string())
    } else {
        (
            Some(CheckState::Passed),
            format!("All {} checks passed", checks.len()),
        )
    }
}

/// The first issue key, such as `ABC-123`, in a title or a branch name.
fn jira_key(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(start) = rest.find(|character: char| character.is_ascii_alphanumeric()) {
        rest = rest.get(start..)?;
        let project_end = rest
            .find(|character: char| !character.is_ascii_alphanumeric())
            .unwrap_or(rest.len());
        let (project, after) = rest.split_at(project_end);
        let is_project = project.len() >= 2
            && project.starts_with(|character: char| character.is_ascii_uppercase())
            && project
                .chars()
                .all(|character| character.is_ascii_uppercase() || character.is_ascii_digit());
        if is_project && let Some(after) = after.strip_prefix('-') {
            let number_end = after
                .find(|character: char| !character.is_ascii_digit())
                .unwrap_or(after.len());
            let (number, after) = after.split_at(number_end);
            if !number.is_empty() && !after.starts_with(char::is_alphanumeric) {
                return Some(format!("{project}-{number}"));
            }
        }
        rest = after;
    }
    None
}

fn review_prompt(repository: &str, pull_request: &PullRequest, head: &str) -> String {
    let number = pull_request.summary.number;
    format!(
        "Please review pull request #{number} of {repository}.\n\n\
         Title: {title}\n\
         URL: {url}\n\
         Base: {base}\n\
         Head: {head} at {sha}\n\n\
         Read the changes with `gh pr diff {number} --repo {repository}`, and look at the \
         surrounding code where it matters. Point out bugs, risks and missing tests, with file \
         and line. Report your findings here in the chat. Don't post comments, reviews or \
         anything else to GitHub.",
        title = pull_request.summary.title,
        url = pull_request.url,
        base = pull_request.base_ref,
        sha = short_sha(&pull_request.head_sha),
    )
}

fn short_sha(sha: &SharedString) -> SharedString {
    sha.get(..7).unwrap_or(sha).to_string().into()
}

/// Text on GitHub is written by others, so its links only get to open web pages.
fn muted(text: impl Into<SharedString>) -> Label {
    Label::new(text).size(LabelSize::Small).color(Color::Muted)
}

fn small_icon(name: IconName) -> Icon {
    Icon::new(name).size(IconSize::Small).color(Color::Muted)
}

fn branch_label(name: SharedString, cx: &App) -> Label {
    Label::new(name)
        .size(LabelSize::Small)
        .color(Color::Accent)
        .buffer_font(cx)
}

fn card(cx: &App) -> Div {
    v_flex()
        .w_full()
        .rounded_md()
        .border_1()
        .border_color(cx.theme().colors().border)
        .bg(cx.theme().colors().panel_background)
}

fn card_header(cx: &App) -> Div {
    h_flex()
        .px_3()
        .py_1p5()
        .gap_2()
        .border_b_1()
        .border_color(cx.theme().colors().border)
}

fn sidebar_section(title: &'static str) -> Div {
    v_flex().gap_1p5().child(
        Label::new(title)
            .size(LabelSize::XSmall)
            .color(Color::Muted),
    )
}

fn state_color(state: PullRequestState) -> Color {
    match state {
        PullRequestState::Open => Color::Success,
        PullRequestState::Draft => Color::Muted,
        PullRequestState::Merged => Color::Accent,
        PullRequestState::Closed => Color::Error,
    }
}

fn state_chip(state: PullRequestState) -> Chip {
    let label = match state {
        PullRequestState::Open => "Open",
        PullRequestState::Draft => "Draft",
        PullRequestState::Merged => "Merged",
        PullRequestState::Closed => "Closed",
    };
    Chip::new(label)
        .label_color(state_color(state))
        .icon(IconName::PullRequest)
        .icon_color(state_color(state))
}

fn review_chip(state: ReviewState) -> Chip {
    let (label, color) = match state {
        ReviewState::Pending => ("Pending", Color::Muted),
        ReviewState::Commented => ("Commented", Color::Muted),
        ReviewState::Approved => ("Approved", Color::Success),
        ReviewState::ChangesRequested => ("Changes Requested", Color::Warning),
        ReviewState::Dismissed => ("Dismissed", Color::Muted),
    };
    Chip::new(label).label_color(color)
}

fn reviewer_icon(state: Option<ReviewState>) -> Icon {
    let (icon, color) = match state {
        Some(ReviewState::Approved) => (IconName::Check, Color::Success),
        Some(ReviewState::ChangesRequested) => (IconName::Warning, Color::Warning),
        Some(ReviewState::Commented) => (IconName::Chat, Color::Muted),
        Some(ReviewState::Dismissed) => (IconName::Dash, Color::Muted),
        Some(ReviewState::Pending) | None => (IconName::Clock, Color::Muted),
    };
    Icon::new(icon).size(IconSize::Small).color(color)
}

fn check_icon(state: Option<CheckState>) -> Icon {
    let (icon, color) = match state {
        Some(CheckState::Passed) => (IconName::Check, Color::Success),
        Some(CheckState::Failed) => (IconName::XCircle, Color::Error),
        Some(CheckState::Pending) => (IconName::LoadCircle, Color::Warning),
        Some(CheckState::Skipped) | None => (IconName::Dash, Color::Muted),
    };
    Icon::new(icon).size(IconSize::Small).color(color)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_jira_key() {
        let key = |text| jira_key(text);
        assert_eq!(
            key("SHOP-142 Add free shipping").as_deref(),
            Some("SHOP-142")
        );
        assert_eq!(key("[AB2-1] Fix").as_deref(), Some("AB2-1"));
        assert_eq!(key("SHOP-142-free-shipping").as_deref(), Some("SHOP-142"));
        assert_eq!(key("feature/SHOP-7_cart").as_deref(), Some("SHOP-7"));
        assert_eq!(key("fix-SHOP-9").as_deref(), Some("SHOP-9"));
        assert_eq!(key("Añade SHOP-3").as_deref(), Some("SHOP-3"));
        assert_eq!(key("shop-142"), None);
        assert_eq!(key("A-1"), None);
        assert_eq!(key("SHOP-12a"), None);
        assert_eq!(key("SHOP-"), None);
        assert_eq!(key(""), None);
    }

    #[test]
    fn test_review_rules() {
        use ReviewVerdict::*;

        assert_eq!(review_problem(Approve, false, false, 0), None);
        assert!(review_problem(Approve, true, true, 1).is_some());
        assert!(review_problem(RequestChanges, true, true, 1).is_some());
        assert_eq!(review_problem(Comment, true, true, 0), None);
        for verdict in [Comment, RequestChanges] {
            assert!(review_problem(verdict, false, false, 0).is_some());
            assert_eq!(review_problem(verdict, false, true, 0), None);
            assert_eq!(review_problem(verdict, false, false, 1), None);
        }
    }

    #[test]
    fn test_merge_problem() {
        assert_eq!(merge_status_problem(MergeStatus::Ready, false), None);
        assert_eq!(merge_status_problem(MergeStatus::BehindBase, true), None);
        for status in [
            MergeStatus::BehindBase,
            MergeStatus::Unknown,
            MergeStatus::Blocked,
            MergeStatus::Conflicts,
            MergeStatus::Draft,
        ] {
            assert!(merge_status_problem(status, false).is_some());
        }
    }

    #[test]
    fn test_checks_summary() {
        let check = |state| Check {
            name: "test".into(),
            state,
            description: None,
            url: None,
        };
        assert_eq!(checks_summary(&[]).0, None);
        assert_eq!(
            checks_summary(&[check(CheckState::Passed), check(CheckState::Skipped)]),
            (Some(CheckState::Passed), "All 2 checks passed".to_string())
        );
        assert_eq!(
            checks_summary(&[check(CheckState::Pending), check(CheckState::Failed)]).0,
            Some(CheckState::Failed)
        );
    }
}
