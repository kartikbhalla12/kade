use crate::{
    github::{self, CheckState, PullRequestList, PullRequestState, PullRequestSummary},
    pull_request_view::PullRequestView,
    store::{PullRequestStore, StoreState},
};
use anyhow::{Context as _, Result};
use collections::HashSet;
use editor::{Editor, EditorEvent};
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, ClipboardItem, Context, DismissEvent, Entity,
    EventEmitter, FocusHandle, Focusable, ListAlignment, ListState, MouseButton, MouseDownEvent,
    Pixels, Point, Render, SharedString, Subscription, Task, WeakEntity, Window, anchored,
    deferred, list, px,
};
use menu::{Cancel, Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use notifications::status_toast::StatusToast;
use ui::{CommonAnimationExt as _, ContextMenu, Tooltip, WithScrollbar as _, prelude::*};
use util::ResultExt as _;
use workspace::{
    Panel, Workspace,
    dock::{DockPosition, PanelEvent},
};
use zed_actions::pull_requests_panel::ToggleFocus;

const PANEL_KEY: &str = "PullRequestsPanel";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Group {
    ThisBranch,
    AwaitingMyReview,
    Mine,
    Others,
}

impl Group {
    const ALL: [Self; 4] = [
        Self::ThisBranch,
        Self::AwaitingMyReview,
        Self::Mine,
        Self::Others,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::ThisBranch => "This Branch",
            Self::AwaitingMyReview => "Waiting for My Review",
            Self::Mine => "Mine",
            Self::Others => "Others",
        }
    }
}

/// The branch that is checked out, to find its pull request.
struct CurrentBranch {
    /// The local name, and the name on the remote when it differs.
    names: Vec<String>,
    is_default: bool,
    repository_owner: SharedString,
}

impl CurrentBranch {
    fn is_head_of(&self, pull_request: &PullRequestSummary) -> bool {
        let is_same_repository = pull_request
            .head_owner
            .as_ref()
            .is_some_and(|owner| owner.eq_ignore_ascii_case(&self.repository_owner));
        // Forks often open pull requests from their own default branch, which
        // isn't the one that is checked out here.
        (is_same_repository || !self.is_default)
            && self
                .names
                .iter()
                .any(|name| name.as_str() == pull_request.head_ref.as_ref())
    }
}

fn group_of(
    pull_request: &PullRequestSummary,
    viewer: &str,
    branch: Option<&CurrentBranch>,
) -> Group {
    if branch.is_some_and(|branch| branch.is_head_of(pull_request)) {
        Group::ThisBranch
    } else if pull_request.awaits_my_review {
        Group::AwaitingMyReview
    } else if pull_request.author.eq_ignore_ascii_case(viewer) {
        Group::Mine
    } else {
        Group::Others
    }
}

/// Whether every word of the query is in the title, author, labels or number.
fn matches_query(pull_request: &PullRequestSummary, query: &str) -> bool {
    let title = pull_request.title.to_lowercase();
    let author = pull_request.author.to_lowercase();
    let number = format!("#{}", pull_request.number);
    query.to_lowercase().split_whitespace().all(|word| {
        title.contains(word)
            || author.contains(word)
            || number.contains(word)
            || pull_request
                .labels
                .iter()
                .any(|label| label.to_lowercase().contains(word))
    })
}

#[derive(Clone, Debug, PartialEq)]
enum Entry {
    Header { group: Group, count: usize },
    PullRequest(PullRequestSummary),
    HasMore,
}

impl Entry {
    fn selection(&self) -> Option<Selection> {
        match self {
            Self::Header { group, .. } => Some(Selection::Group(*group)),
            Self::PullRequest(pull_request) => Some(Selection::PullRequest(pull_request.number)),
            Self::HasMore => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Selection {
    Group(Group),
    PullRequest(u64),
}

fn build_entries(
    pull_requests: &PullRequestList,
    branch: Option<&CurrentBranch>,
    query: &str,
    collapsed: &HashSet<Group>,
) -> Vec<Entry> {
    let is_filtering = !query.trim().is_empty();
    let mut entries = Vec::new();
    for group in Group::ALL {
        let members = pull_requests
            .open
            .iter()
            .filter(|pull_request| {
                group_of(pull_request, &pull_requests.viewer, branch) == group
                    && matches_query(pull_request, query)
            })
            .collect::<Vec<_>>();
        if members.is_empty() {
            continue;
        }
        entries.push(Entry::Header {
            group,
            count: members.len(),
        });
        if is_filtering || !collapsed.contains(&group) {
            entries.extend(members.into_iter().cloned().map(Entry::PullRequest));
        }
    }
    if pull_requests.has_more {
        entries.push(Entry::HasMore);
    }
    entries
}

pub struct PullRequestsPanel {
    workspace: WeakEntity<Workspace>,
    store: Entity<PullRequestStore>,
    focus_handle: FocusHandle,
    filter_editor: Entity<Editor>,
    entries: Vec<Entry>,
    list_state: ListState,
    collapsed: HashSet<Group>,
    selection: Option<Selection>,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    checkout_task: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
        workspace.toggle_panel_focus::<PullRequestsPanel>(window, cx);
    });
}

impl PullRequestsPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            let project = workspace.project().clone();
            let workspace = workspace.weak_handle();
            cx.new(|cx| {
                let store = cx.new(|cx| PullRequestStore::new(project, window, cx));
                Self::new(workspace, store, window, cx)
            })
        })
    }

    fn new(
        workspace: WeakEntity<Workspace>,
        store: Entity<PullRequestStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Filter by title, author or label", window, cx);
            editor
        });
        let subscriptions = [
            cx.observe(&store, |this, _, cx| this.update_entries(cx)),
            cx.subscribe(&filter_editor, |this, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    this.update_entries(cx);
                }
            }),
        ];
        let mut this = Self {
            workspace,
            store,
            focus_handle: cx.focus_handle(),
            filter_editor,
            entries: Vec::new(),
            list_state: ListState::new(0, ListAlignment::Top, px(1000.)),
            collapsed: HashSet::default(),
            selection: None,
            context_menu: None,
            checkout_task: None,
            _subscriptions: subscriptions,
        };
        this.update_entries(cx);
        this
    }

    fn current_branch(&self, cx: &App) -> Option<CurrentBranch> {
        let store = self.store.read(cx);
        let repository_owner = store.client()?.repository().owner.clone();
        let repository = store.repository()?.read(cx);
        let branch = repository.branch.as_ref()?;
        let mut names = vec![branch.name().to_string()];
        if let Some(name) = branch
            .upstream
            .as_ref()
            .and_then(|upstream| upstream.branch_name())
            && name != branch.name()
        {
            names.push(name.to_string());
        }
        let is_default = repository
            .remote_default_branch
            .as_ref()
            .is_some_and(|default| {
                names.iter().any(|name| {
                    default.as_ref() == name.as_str() || default.ends_with(&format!("/{name}"))
                })
            });
        Some(CurrentBranch {
            names,
            is_default,
            repository_owner,
        })
    }

    fn update_entries(&mut self, cx: &mut Context<Self>) {
        let query = self.filter_editor.read(cx).text(cx);
        let entries = match self.store.read(cx).state() {
            StoreState::Ready(pull_requests) => build_entries(
                pull_requests,
                self.current_branch(cx).as_ref(),
                &query,
                &self.collapsed,
            ),
            _ => Vec::new(),
        };
        if entries != self.entries {
            let scroll_top = self.list_state.logical_scroll_top();
            self.list_state.reset(entries.len());
            self.list_state.scroll_to(scroll_top);
            self.entries = entries;
        }
        if self.selected_index().is_none() {
            self.selection = None;
        }
        cx.notify();
    }

    fn selected_index(&self) -> Option<usize> {
        let selection = self.selection?;
        self.entries
            .iter()
            .position(|entry| entry.selection() == Some(selection))
    }

    fn select_index(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(selection) = self.entries.get(index).and_then(Entry::selection) {
            self.selection = Some(selection);
            self.list_state.scroll_to_reveal_item(index);
            cx.notify();
        }
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        let index = self.selected_index().map_or(0, |index| index + 1);
        self.select_index(index, cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected_index() {
            self.select_index(index.saturating_sub(1), cx);
        } else {
            self.select_last(&SelectLast, cx);
        }
    }

    fn select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.select_index(0, cx);
    }

    fn select_last(&mut self, _: &SelectLast, cx: &mut Context<Self>) {
        if let Some(index) = self
            .entries
            .iter()
            .rposition(|entry| entry.selection().is_some())
        {
            self.select_index(index, cx);
        }
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        // After typing a filter, enter opens the first match.
        let entry = match self.selected_index() {
            Some(index) => self.entries.get(index),
            None => self
                .entries
                .iter()
                .find(|entry| matches!(entry, Entry::PullRequest(_))),
        };
        match entry.cloned() {
            Some(Entry::Header { group, .. }) => self.toggle_group(group, cx),
            Some(Entry::PullRequest(pull_request)) => {
                self.open_pull_request(&pull_request, window, cx)
            }
            Some(Entry::HasMore) | None => {
                if let Some(number) = self.typed_number(cx) {
                    self.open_number(number, format!("Pull Request {number}").into(), window, cx);
                }
            }
        }
    }

    /// Closed and older pull requests are not in the list, but can be opened by
    /// their number.
    fn typed_number(&self, cx: &App) -> Option<u64> {
        let text = self.filter_editor.read(cx).text(cx);
        text.trim()
            .trim_start_matches('#')
            .parse()
            .ok()
            .filter(|number| *number > 0)
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter_editor.read(cx).text(cx).is_empty() {
            cx.propagate();
        } else {
            self.filter_editor
                .update(cx, |editor, cx| editor.clear(window, cx));
        }
    }

    fn toggle_group(&mut self, group: Group, cx: &mut Context<Self>) {
        if !self.collapsed.remove(&group) {
            self.collapsed.insert(group);
        }
        self.update_entries(cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.refresh(cx));
    }

    fn open_pull_request(
        &mut self,
        pull_request: &PullRequestSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selection = Some(Selection::PullRequest(pull_request.number));
        cx.notify();
        self.open_number(pull_request.number, pull_request.title.clone(), window, cx);
    }

    fn open_number(
        &mut self,
        number: u64,
        title: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let store = self.store.clone();
        // Opening a tab can read the panels, and this one is being updated.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    PullRequestView::open(store, number, title, workspace, window, cx);
                })
                .log_err();
        });
    }

    fn check_out(&mut self, number: u64, cx: &mut Context<Self>) {
        if self.checkout_task.is_some() {
            return;
        }
        let store = self.store.read(cx);
        let Some((client, repository)) = store.client().zip(store.repository()) else {
            return;
        };
        let client = client.clone();
        let directory = repository.read(cx).work_directory_abs_path.clone();
        let checkout = cx.background_spawn(async move {
            github::checkout(&directory, &client, number)
                .await
                .with_context(|| format!("Could not check out #{number}"))
        });
        self.checkout_task = Some(cx.spawn(async move |this, cx| {
            let result = checkout.await;
            this.update(cx, |this, cx| {
                this.checkout_task = None;
                cx.notify();
                this.workspace
                    .update(cx, |workspace, cx| match result {
                        Ok(()) => {
                            let toast = StatusToast::new(
                                format!("Checked out #{number}"),
                                cx,
                                |toast, _| {
                                    toast.icon(
                                        Icon::new(IconName::GitBranch)
                                            .size(IconSize::Small)
                                            .color(Color::Muted),
                                    )
                                },
                            );
                            workspace.toggle_status_toast(toast, cx);
                        }
                        Err(error) => workspace.show_error(format!("{error:#}"), cx),
                    })
                    .log_err();
            })
            .ok();
        }));
        cx.notify();
    }

    fn deploy_context_menu(
        &mut self,
        pull_request: PullRequestSummary,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.store.read(cx).client() else {
            return;
        };
        let number = pull_request.number;
        let repository = client.repository();
        let url = format!(
            "https://github.com/{}/{}/pull/{number}",
            repository.owner, repository.name
        );
        self.selection = Some(Selection::PullRequest(number));
        let this = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            menu.entry("Open", None, {
                let this = this.clone();
                move |window, cx| {
                    this.update(cx, |this, cx| {
                        this.open_pull_request(&pull_request, window, cx)
                    })
                    .log_err();
                }
            })
            .entry("Check Out Branch", None, move |_, cx| {
                this.update(cx, |this, cx| this.check_out(number, cx))
                    .log_err();
            })
            .separator()
            .entry("Copy Link", None, {
                let url = url.clone();
                move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(url.clone()))
            })
            .entry("Open on GitHub", None, move |_, cx| cx.open_url(&url))
        });
        window.focus(&menu.focus_handle(cx), cx);
        let subscription =
            cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
                if this
                    .context_menu
                    .take()
                    .is_some_and(|(menu, _, _)| menu.focus_handle(cx).contains_focused(window, cx))
                {
                    window.focus(&this.filter_editor.focus_handle(cx), cx);
                }
                cx.notify();
            });
        self.context_menu = Some((menu, position, subscription));
        cx.notify();
    }

    fn render_entry(&mut self, index: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.entries.get(index) else {
            return div().into_any_element();
        };
        let is_selected = self.selection.is_some() && entry.selection() == self.selection;
        match entry {
            Entry::Header { group, count } => self.render_header(*group, *count, is_selected, cx),
            Entry::PullRequest(pull_request) => {
                self.render_pull_request(pull_request, is_selected, cx)
            }
            Entry::HasMore => div()
                .px_3()
                .py_2()
                .child(
                    Label::new("Older pull requests are only listed on GitHub.")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element(),
        }
    }

    fn render_header(
        &self,
        group: Group,
        count: usize,
        is_selected: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let is_filtering = !self.filter_editor.read(cx).is_empty(cx);
        let icon = if self.collapsed.contains(&group) && !is_filtering {
            IconName::ChevronRight
        } else {
            IconName::ChevronDown
        };
        let colors = cx.theme().colors();
        h_flex()
            .id(("pull-request-group", group as usize))
            .w_full()
            .px_2()
            .py_1()
            .gap_1()
            .cursor_pointer()
            .hover(|style| style.bg(colors.ghost_element_hover))
            .when(is_selected, |this| this.bg(colors.ghost_element_selected))
            .child(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
            .child(Label::new(group.title()).size(LabelSize::Small))
            .child(div().flex_1())
            .child(
                div()
                    .px_1p5()
                    .rounded_sm()
                    .bg(colors.element_selected)
                    .child(Label::new(count.to_string()).size(LabelSize::XSmall)),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(group, cx)))
            .into_any_element()
    }

    fn render_pull_request(
        &self,
        pull_request: &PullRequestSummary,
        is_selected: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let number = pull_request.number;
        let is_draft = pull_request.state == PullRequestState::Draft;
        let mut details = format!("#{number} · {}", pull_request.author);
        if is_draft {
            details.push_str(" · Draft");
        }
        let colors = cx.theme().colors();
        h_flex()
            .id(("pull-request", number))
            .w_full()
            .items_start()
            .gap_2()
            .pl_3()
            .pr_2()
            .py_1()
            .border_l_2()
            .border_color(gpui::transparent_black())
            .cursor_pointer()
            .hover(|style| style.bg(colors.ghost_element_hover))
            .when(is_selected, |this| {
                this.bg(colors.ghost_element_selected)
                    .border_color(colors.text_accent)
            })
            .child(
                div().pt_0p5().child(
                    Icon::new(IconName::PullRequest)
                        .size(IconSize::Small)
                        .color(if is_draft {
                            Color::Muted
                        } else {
                            Color::Success
                        }),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(Label::new(pull_request.title.clone()).truncate())
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Label::new(details)
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .truncate(),
                                ),
                            )
                            .when(pull_request.comment_count > 0, |this| {
                                this.child(
                                    h_flex()
                                        .flex_none()
                                        .gap_0p5()
                                        .child(
                                            Icon::new(IconName::Chat)
                                                .size(IconSize::XSmall)
                                                .color(Color::Muted),
                                        )
                                        .child(
                                            Label::new(pull_request.comment_count.to_string())
                                                .size(LabelSize::Small)
                                                .color(Color::Muted),
                                        ),
                                )
                            })
                            .children(
                                pull_request
                                    .checks
                                    .map(|checks| render_checks(number, checks)),
                            ),
                    ),
            )
            .on_click(cx.listener({
                let pull_request = pull_request.clone();
                move |this, _, window, cx| this.open_pull_request(&pull_request, window, cx)
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener({
                    let pull_request = pull_request.clone();
                    move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.deploy_context_menu(pull_request.clone(), event.position, window, cx);
                    }
                }),
            )
            .into_any_element()
    }

    fn render_message(
        &self,
        title: impl Into<SharedString>,
        details: Option<SharedString>,
        can_retry: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        v_flex()
            .p_4()
            .gap_2()
            .items_center()
            .text_center()
            .child(Label::new(title).color(Color::Muted))
            .children(details.map(|details| {
                Label::new(details)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
            }))
            .when(can_retry, |this| {
                this.child(
                    Button::new("retry", "Try Again")
                        .style(ButtonStyle::Outlined)
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )
            })
            .into_any_element()
    }

    fn render_content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.store.read(cx).state() {
            StoreState::NoRepository => {
                self.render_message("Open a project with a Git repository", None, false, cx)
            }
            StoreState::NotOnGitHub => {
                self.render_message("This repository is not on GitHub", None, false, cx)
            }
            StoreState::SignedOut(message) => {
                self.render_message("Sign in to GitHub", Some(message.clone()), true, cx)
            }
            StoreState::Loading => self.render_message("Loading pull requests…", None, false, cx),
            StoreState::Failed(message) => self.render_message(
                "Could not load the pull requests",
                Some(message.clone()),
                true,
                cx,
            ),
            StoreState::Ready(pull_requests) => {
                let has_match = self
                    .entries
                    .iter()
                    .any(|entry| !matches!(entry, Entry::HasMore));
                if pull_requests.open.is_empty() && self.typed_number(cx).is_none() {
                    self.render_message("No open pull requests", None, false, cx)
                } else if !has_match {
                    let hint = self
                        .typed_number(cx)
                        .map(|number| format!("Press Enter to open #{number}").into());
                    self.render_message("No pull request matches the filter", hint, false, cx)
                } else {
                    v_flex()
                        .size_full()
                        .child(
                            list(self.list_state.clone(), cx.processor(Self::render_entry))
                                .size_full(),
                        )
                        .vertical_scrollbar_beside(&self.list_state, window, cx)
                        .into_any_element()
                }
            }
        }
    }
}

fn render_checks(number: u64, checks: CheckState) -> impl IntoElement {
    let (icon, color, description) = match checks {
        CheckState::Pending => (IconName::LoadCircle, Color::Warning, "Checks are running"),
        CheckState::Passed => (IconName::Check, Color::Success, "Checks passed"),
        CheckState::Failed => (IconName::Close, Color::Error, "Checks failed"),
        CheckState::Skipped => (IconName::Dash, Color::Muted, "Checks were skipped"),
    };
    div()
        .id(("pull-request-checks", number))
        .flex_none()
        .child(Icon::new(icon).size(IconSize::XSmall).color(color))
        .tooltip(Tooltip::text(description))
}

impl Render for PullRequestsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let is_refreshing = store.is_refreshing();
        let refresh_error = store.refresh_error().cloned();
        let can_refresh = !matches!(
            store.state(),
            StoreState::NoRepository | StoreState::NotOnGitHub
        );
        let colors = cx.theme().colors().clone();

        v_flex()
            .id("pull-requests-panel")
            .key_context(PANEL_KEY)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(|this, action: &SelectLast, _, cx| {
                this.select_last(action, cx);
            }))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .size_full()
            .overflow_hidden()
            .bg(colors.panel_background)
            .child(
                h_flex()
                    .flex_none()
                    .px_3()
                    .py_1p5()
                    .gap_1()
                    .child(Label::new("Pull Requests").weight(gpui::FontWeight::SEMIBOLD))
                    .child(div().flex_1())
                    .when(self.checkout_task.is_some(), |this| {
                        this.child(
                            Label::new("Checking out…")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    })
                    .child(if is_refreshing {
                        div()
                            .p_1()
                            .child(
                                Icon::new(IconName::LoadCircle)
                                    .size(IconSize::Small)
                                    .color(Color::Muted)
                                    .with_rotate_animation(2),
                            )
                            .into_any_element()
                    } else {
                        IconButton::new("refresh-pull-requests", IconName::RotateCw)
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .disabled(!can_refresh)
                            .tooltip(Tooltip::text("Refresh"))
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))
                            .into_any_element()
                    })
                    .child(
                        IconButton::new("create-pull-request", IconName::Plus)
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .disabled(!can_refresh)
                            .tooltip(Tooltip::text("Create Pull Request for This Branch"))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(
                                    zed_actions::git::CreatePullRequest.boxed_clone(),
                                    cx,
                                );
                            }),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .mx_2()
                    .mb_1()
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .rounded_sm()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.editor_background)
                    .child(
                        Icon::new(IconName::MagnifyingGlass)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(div().flex_1().min_w_0().child(self.filter_editor.clone())),
            )
            .children(refresh_error.map(|error| {
                h_flex()
                    .id("pull-requests-refresh-error")
                    .flex_none()
                    .px_3()
                    .py_1()
                    .gap_1p5()
                    .child(
                        Icon::new(IconName::Warning)
                            .size(IconSize::XSmall)
                            .color(Color::Warning),
                    )
                    .child(
                        Label::new("Could not refresh")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .tooltip(Tooltip::text(error))
            }))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_content(window, cx)),
            )
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(
                    anchored()
                        .position(*position)
                        .anchor(gpui::Anchor::TopLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

impl EventEmitter<PanelEvent> for PullRequestsPanel {}

impl Focusable for PullRequestsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Panel for PullRequestsPanel {
    fn persistent_name() -> &'static str {
        PANEL_KEY
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn activation_focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter_editor.focus_handle(cx)
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Left
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Left
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(350.)
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::PullRequest)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Pull Requests Panel")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        4
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::OffsetDateTime;

    fn pull_request(number: u64, title: &str, author: &str, head_ref: &str) -> PullRequestSummary {
        PullRequestSummary {
            number,
            title: title.to_string().into(),
            author: author.to_string().into(),
            state: PullRequestState::Open,
            head_ref: head_ref.to_string().into(),
            head_owner: Some("shop".into()),
            checks: None,
            comment_count: 0,
            labels: vec!["Checkout".into()],
            awaits_my_review: false,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn branch(name: &str, is_default: bool) -> CurrentBranch {
        CurrentBranch {
            names: vec![name.to_string()],
            is_default,
            repository_owner: "Shop".into(),
        }
    }

    fn describe(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| match entry {
                Entry::Header { group, count } => format!("{} ({count})", group.title()),
                Entry::PullRequest(pull_request) => format!("#{}", pull_request.number),
                Entry::HasMore => "more".to_string(),
            })
            .collect()
    }

    #[test]
    fn test_each_pull_request_is_in_the_first_group_that_fits() {
        let mut to_review = pull_request(2, "Search", "alex", "search");
        to_review.awaits_my_review = true;
        let pull_requests = PullRequestList {
            viewer: "sam".into(),
            open: vec![
                pull_request(1, "Shipping", "Sam", "shipping"),
                to_review,
                pull_request(3, "Gift cards", "sam", "gift-cards"),
                pull_request(4, "Sort", "alex", "sort"),
            ],
            has_more: true,
        };
        let branch = branch("shipping", false);
        assert_eq!(
            describe(&build_entries(
                &pull_requests,
                Some(&branch),
                "",
                &HashSet::default()
            )),
            [
                "This Branch (1)",
                "#1",
                "Waiting for My Review (1)",
                "#2",
                "Mine (1)",
                "#3",
                "Others (1)",
                "#4",
                "more"
            ]
        );

        let collapsed = HashSet::from_iter([Group::Mine]);
        assert_eq!(
            describe(&build_entries(&pull_requests, None, "", &collapsed)),
            [
                "Waiting for My Review (1)",
                "#2",
                "Mine (2)",
                "Others (1)",
                "#4",
                "more"
            ]
        );
        assert_eq!(
            describe(&build_entries(&pull_requests, None, "gift", &collapsed)),
            ["Mine (1)", "#3", "more"],
            "matches in a collapsed group are shown"
        );
    }

    #[test]
    fn test_default_branch_of_a_fork_is_not_the_current_branch() {
        let mut from_fork = pull_request(1, "Fix", "alex", "main");
        from_fork.head_owner = Some("alex".into());
        assert!(!branch("main", true).is_head_of(&from_fork));

        from_fork.head_ref = "fix".into();
        assert!(branch("fix", false).is_head_of(&from_fork));
        assert!(!branch("other", false).is_head_of(&from_fork));
    }

    #[test]
    fn test_filter_matches_every_word() {
        let pull_request = pull_request(87, "Add free shipping", "sam-demo", "shipping");
        for query in ["", "FREE", "sam ship", "#87", "87", "checkout add"] {
            assert!(matches_query(&pull_request, query), "{query:?}");
        }
        for query in ["#88", "free alex", "bug"] {
            assert!(!matches_query(&pull_request, query), "{query:?}");
        }
    }
}
