use super::*;
use crate::issue_links::linked_subject;
use gpui::UniformListDecoration;
use serde::{Deserialize, Serialize};
use ui::{ContextMenuEntry, PopoverMenu, TintColor};

const SECTION_LANES: LaneGeometry = LaneGeometry {
    left_padding: px(6.0),
    lane_width: px(12.0),
};
const MAX_VISIBLE_LANES: usize = 12;
const NODE_RADIUS: Pixels = px(4.0);
const HEAD_NODE_RADIUS: Pixels = px(5.0);
pub(super) const MIN_HEIGHT: Pixels = px(96.0);
const DEFAULT_HEIGHT: Pixels = px(280.0);
/// Keeps the changes list and commit box usable however far the section is dragged.
pub(super) const MAX_WINDOW_FRACTION: f32 = 0.7;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GraphScope {
    /// The current branch, its upstream and the branch it was created from.
    #[default]
    Auto,
    AllBranches,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct GraphSectionState {
    pub(crate) expanded: bool,
    height: f32,
    pub(crate) scope: GraphScope,
}

impl Default for GraphSectionState {
    fn default() -> Self {
        Self {
            expanded: true,
            height: DEFAULT_HEIGHT.into(),
            scope: GraphScope::default(),
        }
    }
}

pub(crate) enum GraphSectionEvent {
    StateChanged,
}

struct DraggedGraphSectionEdge;

enum BaseBranch {
    Resolving,
    Resolved(Option<SharedString>),
}

/// The commit graph shown below the changes in the git panel.
pub(crate) struct GraphSection {
    state: GraphSectionState,
    max_window_fraction: f32,
    workspace: WeakEntity<Workspace>,
    repository: Option<Entity<Repository>>,
    base_branch: BaseBranch,
    graph_data: GraphData,
    /// The source `graph_data` was loaded from. `None` once it is outdated, in
    /// which case the old rows stay visible until new ones arrive.
    loaded_source: Option<LogSource>,
    is_loading: bool,
    error: Option<SharedString>,
    selected_sha: Option<Oid>,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    open_commit_task: Option<Task<Option<()>>>,
    _base_branch_task: Option<Task<()>>,
    _repository_subscription: Option<Subscription>,
}

impl EventEmitter<GraphSectionEvent> for GraphSection {}

impl GraphSection {
    pub(crate) fn new(
        state: GraphSectionState,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            state,
            max_window_fraction: MAX_WINDOW_FRACTION,
            workspace,
            repository: None,
            base_branch: BaseBranch::Resolving,
            graph_data: GraphData::new(accent_colors_count(cx.theme().accents())),
            loaded_source: None,
            is_loading: true,
            error: None,
            selected_sha: None,
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            context_menu: None,
            open_commit_task: None,
            _base_branch_task: None,
            _repository_subscription: None,
        }
    }

    /// The branch the current one was created from, once it is known.
    pub(crate) fn base_branch(&self) -> Option<&SharedString> {
        match &self.base_branch {
            BaseBranch::Resolving => None,
            BaseBranch::Resolved(base_branch) => base_branch.as_ref(),
        }
    }

    pub(crate) fn set_max_window_fraction(&mut self, fraction: f32, cx: &mut Context<Self>) {
        if self.max_window_fraction == fraction {
            return;
        }
        self.max_window_fraction = fraction;
        cx.notify();
    }

    pub(crate) fn state(&self) -> &GraphSectionState {
        &self.state
    }

    pub(crate) fn set_repository(
        &mut self,
        repository: Option<Entity<Repository>>,
        cx: &mut Context<Self>,
    ) {
        if self.repository == repository {
            return;
        }
        self._repository_subscription = repository
            .as_ref()
            .map(|repository| cx.subscribe(repository, Self::on_repository_event));
        self.repository = repository;
        self.base_branch = BaseBranch::Resolving;
        self.graph_data.clear();
        self.loaded_source = None;
        self.selected_sha = None;
        self.context_menu = None;
        self.open_commit_task = None;
        self.resolve_base_branch(cx);
        cx.notify();
    }

    fn on_repository_event(
        &mut self,
        _: Entity<Repository>,
        event: &RepositoryEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            RepositoryEvent::GraphEvent((source, _), _) => {
                if self
                    .loaded_source
                    .as_ref()
                    .is_none_or(|loaded| loaded == source)
                {
                    cx.notify();
                }
            }
            RepositoryEvent::HeadChanged | RepositoryEvent::BranchListChanged => {
                self.loaded_source = None;
                self.resolve_base_branch(cx);
                cx.notify();
            }
            RepositoryEvent::TagsChanged | RepositoryEvent::StashEntriesChanged => {
                self.loaded_source = None;
                cx.notify();
            }
            _ => {}
        }
    }

    fn resolve_base_branch(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.repository.as_ref() else {
            self._base_branch_task = None;
            return;
        };
        let base_branch = repository.update(cx, |repository, _| repository.base_branch());
        self._base_branch_task = Some(cx.spawn(async move |this, cx| {
            let base_branch = base_branch
                .await
                .ok()
                .and_then(ResultExt::log_err)
                .flatten();
            this.update(cx, |this, cx| {
                this.base_branch = BaseBranch::Resolved(base_branch);
                cx.notify();
            })
            .ok();
        }));
    }

    /// The commits to show, or `None` while that is still being worked out or
    /// when the repository has no commits.
    fn log_source(&self, cx: &App) -> Option<LogSource> {
        let repository = self.repository.as_ref()?.read(cx);
        repository.head_commit.as_ref()?;
        match self.state.scope {
            GraphScope::AllBranches => Some(LogSource::All),
            GraphScope::Auto => {
                let BaseBranch::Resolved(base_branch) = &self.base_branch else {
                    return None;
                };
                let upstream = repository
                    .branch
                    .as_ref()
                    .and_then(|branch| branch.upstream.as_ref())
                    .map(|upstream| upstream.ref_name.clone());
                let mut refs = vec![SharedString::from("HEAD")];
                refs.extend(upstream);
                refs.extend(base_branch.clone());
                Some(LogSource::Refs(refs))
            }
        }
    }

    fn sync_graph_data(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        let Some(source) = self.log_source(cx) else {
            return;
        };
        let is_outdated = self.loaded_source.as_ref() != Some(&source);
        repository.update(cx, |repository, cx| {
            let response =
                repository.graph_data(source.clone(), LogOrder::default(), 0..usize::MAX, cx);
            self.is_loading = response.is_loading;
            self.error = response.error;
            if is_outdated {
                if response.commits.is_empty() && response.is_loading {
                    return;
                }
                self.graph_data.clear();
                self.loaded_source = Some(source);
            }
            if let Some(new_commits) = response.commits.get(self.graph_data.commits.len()..)
                && !new_commits.is_empty()
            {
                self.graph_data.add_commits(new_commits);
            }
        });
    }

    fn head_sha(&self, cx: &App) -> Option<Oid> {
        let repository = self.repository.as_ref()?.read(cx);
        repository.head_commit.as_ref()?.sha.parse().ok()
    }

    fn toggle_expanded(&mut self, cx: &mut Context<Self>) {
        self.state.expanded = !self.state.expanded;
        cx.emit(GraphSectionEvent::StateChanged);
        cx.notify();
    }

    pub(crate) fn set_scope(&mut self, scope: GraphScope, cx: &mut Context<Self>) {
        if self.state.scope != scope {
            self.state.scope = scope;
            // The new commits may arrive later, and only an outdated graph waits
            // for those of another source.
            self.loaded_source = None;
            self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
            cx.emit(GraphSectionEvent::StateChanged);
            cx.notify();
        }
    }

    fn scroll_to_head(&mut self, cx: &mut Context<Self>) {
        let Some(head_sha) = self.head_sha(cx) else {
            return;
        };
        if let Some(index) = self
            .graph_data
            .commits
            .iter()
            .position(|commit| commit.data.sha == head_sha)
        {
            self.scroll_handle
                .scroll_to_item(index, ScrollStrategy::Center);
            self.selected_sha = Some(head_sha);
            cx.notify();
        }
    }

    fn open_commit(
        &mut self,
        sha: Oid,
        keep_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository.as_ref() else {
            return;
        };
        self.selected_sha = Some(sha);
        // Replacing the task drops a commit that is still loading, so clicking
        // through commits quickly always ends on the last one clicked.
        self.open_commit_task = Some(CommitView::open_task(
            sha.to_string(),
            repository.downgrade(),
            self.workspace.clone(),
            CommitViewOptions {
                preview: !keep_open,
                ..Default::default()
            },
            window,
            cx,
        ));
        cx.notify();
    }

    fn deploy_context_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(commit) = self.graph_data.commits.get(index) else {
            return;
        };
        let sha = commit.data.sha;
        let menu = commit_context_menu(
            CommitContextMenuData {
                sha,
                tag_names: commit
                    .data
                    .tag_names()
                    .into_iter()
                    .map(|name| SharedString::from(name.to_string()))
                    .collect(),
            },
            CommitContextMenuSource::GitPanel,
            None,
            self.focus_handle.clone(),
            None,
            self.repository.as_ref().map(Entity::downgrade),
            self.workspace.clone(),
            window,
            cx,
        );
        self.selected_sha = Some(sha);
        window.focus(&menu.focus_handle(cx), cx);
        let subscription = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.context_menu = None;
            cx.notify();
        });
        self.context_menu = Some((menu, position, subscription));
        cx.notify();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let expanded = self.state.expanded;
        let action_button =
            |id: &'static str, icon, label: &'static str, action: Box<dyn Action>| {
                let tooltip_action = action.boxed_clone();
                IconButton::new(id, icon)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .tooltip(move |_, cx| Tooltip::for_action(label, tooltip_action.as_ref(), cx))
                    .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
            };

        h_flex()
            .flex_none()
            .w_full()
            .h(rems(1.75))
            .pl_2p5()
            .pr_1()
            .gap_1()
            .justify_between()
            .child(
                h_flex()
                    .id("graph-section-toggle")
                    .flex_1()
                    .h_full()
                    .gap_1()
                    .cursor_pointer()
                    .child(
                        Icon::new(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                    )
                    .child(
                        Label::new("Graph")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_expanded(cx))),
            )
            .when(expanded && self.repository.is_some(), |this| {
                this.child(
                    h_flex()
                        .flex_none()
                        .child(self.render_scope_menu(cx))
                        .child(
                            IconButton::new("graph-section-head", IconName::Crosshair)
                                .icon_size(IconSize::Small)
                                .icon_color(Color::Muted)
                                .tooltip(Tooltip::text("Go to Current Commit"))
                                .on_click(cx.listener(|this, _, _, cx| this.scroll_to_head(cx))),
                        )
                        .child(action_button(
                            "graph-section-fetch",
                            IconName::ArrowCircle,
                            "Fetch",
                            git::Fetch.boxed_clone(),
                        ))
                        .child(action_button(
                            "graph-section-pull",
                            IconName::ArrowDown,
                            "Pull",
                            git::Pull.boxed_clone(),
                        ))
                        .child(action_button(
                            "graph-section-push",
                            IconName::ArrowUp,
                            "Push",
                            git::Push.boxed_clone(),
                        ))
                        .child(action_button(
                            "graph-section-open",
                            IconName::Maximize,
                            "Open Full Graph",
                            Open.boxed_clone(),
                        )),
                )
            })
    }

    fn render_scope_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let scope = self.state.scope;
        let this = cx.weak_entity();
        PopoverMenu::new("graph-section-scope")
            .trigger_with_tooltip(
                Button::new(
                    "graph-section-scope-trigger",
                    match scope {
                        GraphScope::Auto => "Auto",
                        GraphScope::AllBranches => "All",
                    },
                )
                .label_size(LabelSize::Small)
                .color(Color::Muted)
                .selected_style(ButtonStyle::Tinted(TintColor::Accent)),
                Tooltip::text("Choose Branches to Show"),
            )
            .menu(move |window, cx| {
                let this = this.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    [
                        (GraphScope::Auto, "Current, Upstream and Base Branch"),
                        (GraphScope::AllBranches, "All Branches"),
                    ]
                    .into_iter()
                    .fold(menu, |menu, (option, label)| {
                        let this = this.clone();
                        menu.item(
                            ContextMenuEntry::new(label)
                                .toggle(IconPosition::End, option == scope)
                                .handler(move |_, cx| {
                                    this.update(cx, |this, cx| this.set_scope(option, cx)).ok();
                                }),
                        )
                    })
                }))
            })
            .anchor(Anchor::BottomRight)
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(repository) = self.repository.clone() else {
            return Vec::new();
        };
        let head_sha = self.head_sha(cx);
        let head_branch_name = repository
            .read(cx)
            .branch
            .as_ref()
            .map(|branch| SharedString::from(branch.name().to_string()));
        range
            .filter_map(|index| {
                let commit = self.graph_data.commits.get(index)?.clone();
                let data = repository.update(cx, |repository, cx| {
                    match repository.fetch_commit_data(commit.data.sha, false, cx) {
                        CommitDataState::Loaded(data) => Some(data.clone()),
                        CommitDataState::Loading(_) => None,
                    }
                });
                Some(self.render_row(
                    index,
                    &commit,
                    data,
                    head_sha == Some(commit.data.sha),
                    &head_branch_name,
                    cx,
                ))
            })
            .collect()
    }

    fn render_row(
        &self,
        index: usize,
        commit: &CommitEntry,
        data: Option<Arc<git::repository::CommitData>>,
        is_head: bool,
        head_branch_name: &Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sha = commit.data.sha;
        let colors = cx.theme().colors();
        let is_selected = self.selected_sha == Some(sha);
        let accent_color = cx
            .theme()
            .accents()
            .color_for_index(commit.color_idx as u32);

        let mut ref_names = commit.data.ref_names.clone();
        GitGraph::prioritize_head_ref(&mut ref_names, head_branch_name);
        let chips = ref_names
            .iter()
            .filter_map(|decoration| {
                let name = GitGraph::ref_name_from_decoration(decoration)?;
                // `origin/HEAD` only repeats the remote's default branch.
                (!name.ends_with("/HEAD"))
                    .then(|| (name, GitGraph::is_head_ref(decoration, head_branch_name)))
            })
            .collect::<Vec<_>>();

        let (subject, author, tooltip_meta) = match data {
            Some(data) => {
                let time = format_timestamp(data.commit_timestamp, GitDateStyle::Relative, cx);
                let mut meta = format!("{}, {time} • {}", data.author_name, sha.display_short());
                for (name, _) in &chips {
                    meta.push('\n');
                    meta.push_str(name);
                }
                (data.subject.clone(), data.author_name.clone(), meta)
            }
            None => (
                SharedString::from("Loading…"),
                SharedString::default(),
                sha.display_short(),
            ),
        };
        let has_context_menu = self.context_menu.is_some();
        let tooltip_title = subject.clone();
        let lane_count = commit.occupied_lanes.min(MAX_VISIBLE_LANES);
        let hidden_chip_count = chips.len().saturating_sub(1);

        h_flex()
            .id(("graph-section-row", index))
            .h(rems(1.5))
            .w_full()
            .pl(SECTION_LANES.left_padding + SECTION_LANES.lane_width * lane_count + px(4.0))
            .pr_2()
            .gap_1p5()
            .cursor_pointer()
            .rounded_md()
            .when(is_selected, |this| this.bg(colors.ghost_element_selected))
            .hover(|style| style.bg(colors.ghost_element_hover))
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .gap_1p5()
                    .overflow_hidden()
                    .child(linked_subject(
                        ("graph-section-issue", index),
                        subject,
                        LabelSize::Small,
                        is_head,
                        cx,
                    ))
                    .when(!author.is_empty(), |this| {
                        this.child(
                            div().flex_none().child(
                                Label::new(author)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                        )
                    }),
            )
            .when_some(chips.into_iter().next(), |this, (name, is_head_ref)| {
                this.child(
                    h_flex()
                        .flex_none()
                        .max_w(rems(9.))
                        .gap_0p5()
                        .overflow_hidden()
                        .child(div().min_w_0().overflow_hidden().child(GitGraph::ref_chip(
                            name,
                            accent_color,
                            is_head_ref,
                            colors.panel_background,
                        )))
                        .when(hidden_chip_count > 0, |this| {
                            this.child(
                                Label::new(format!("+{hidden_chip_count}"))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                        }),
                )
            })
            .when(!has_context_menu, |this| {
                this.tooltip(move |_, cx| {
                    Tooltip::with_meta(tooltip_title.clone(), None, tooltip_meta.clone(), cx)
                })
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.open_commit(sha, event.click_count() > 1, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.deploy_context_menu(index, event.position, window, cx);
                }),
            )
            .into_any_element()
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let placeholder = |message: SharedString| {
            h_flex()
                .size_full()
                .justify_center()
                .child(
                    Label::new(message)
                        .size(LabelSize::Small)
                        .color(Color::Placeholder),
                )
                .into_any_element()
        };

        let has_commits = self
            .repository
            .as_ref()
            .is_some_and(|repository| repository.read(cx).head_commit.is_some());
        if self.repository.is_none() {
            return placeholder("No repository found".into());
        }
        if !has_commits {
            return placeholder("No commits yet".into());
        }
        if self.graph_data.commits.is_empty() {
            return match &self.error {
                Some(error) => placeholder(format!("Failed to load the graph: {error}").into()),
                None => placeholder("Loading commits…".into()),
            };
        }

        div()
            .size_full()
            .child(
                uniform_list(
                    "graph-section-commits",
                    self.graph_data.commits.len(),
                    cx.processor(Self::render_rows),
                )
                .size_full()
                .with_decoration(GraphLanes {
                    section: cx.entity(),
                })
                .track_scroll(&self.scroll_handle),
            )
            .vertical_scrollbar_for(&self.scroll_handle, window, cx)
            .into_any_element()
    }

    fn resize(&mut self, event: &DragMoveEvent<DraggedGraphSectionEdge>, window: &Window) {
        let height = event.bounds.bottom() - event.event.position.y;
        let max_height = (window.viewport_size().height * self.max_window_fraction).max(MIN_HEIGHT);
        self.state.height = height.clamp(MIN_HEIGHT, max_height).into();
    }
}

impl Focusable for GraphSection {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for GraphSection {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let expanded = self.state.expanded;
        if expanded {
            self.sync_graph_data(cx);
        }

        v_flex()
            .id("git-panel-graph-section")
            .relative()
            .flex_none()
            .w_full()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .track_focus(&self.focus_handle)
            .when(expanded, |this| {
                this.h(px(self.state.height))
                    .max_h(window.viewport_size().height * self.max_window_fraction)
                    .on_drag_move::<DraggedGraphSectionEdge>(cx.listener(
                        |this, event, window, cx| {
                            this.resize(event, window);
                            cx.emit(GraphSectionEvent::StateChanged);
                            cx.notify();
                        },
                    ))
            })
            .child(self.render_header(cx))
            .when(expanded, |this| {
                this.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .child(self.render_body(window, cx)),
                )
                .child(
                    div()
                        .id("graph-section-resize-handle")
                        .absolute()
                        .top(px(-3.0))
                        .left_0()
                        .w_full()
                        .h(px(6.0))
                        .cursor_row_resize()
                        .on_drag(DraggedGraphSectionEdge, |_, _, _, cx| cx.new(|_| Empty)),
                )
            })
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(
                    anchored()
                        .position(*position)
                        .anchor(Anchor::TopLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

/// Draws the lanes behind the visible rows of the list.
struct GraphLanes {
    section: Entity<GraphSection>,
}

impl UniformListDecoration for GraphLanes {
    fn compute(
        &self,
        visible_range: Range<usize>,
        bounds: Bounds<Pixels>,
        _scroll_offset: Point<Pixels>,
        item_height: Pixels,
        _item_count: usize,
        _window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let section = self.section.read(cx);
        let head_sha = section.head_sha(cx);
        let first_row = visible_range.start;
        let rows = section
            .graph_data
            .commits
            .get(visible_range.clone())
            .map(<[_]>::to_vec)
            .unwrap_or_default();
        let lines = section
            .graph_data
            .lines
            .iter()
            .filter(|line| {
                line.full_interval.start <= visible_range.end
                    && line.full_interval.end >= visible_range.start
            })
            .cloned()
            .collect::<Vec<_>>();
        // The list's bounds move with its content, so row 0 sits at the top.
        let lanes_bounds = Bounds::new(
            point(
                bounds.origin.x,
                bounds.origin.y + item_height * first_row as f32,
            ),
            gpui::size(
                SECTION_LANES.left_padding + SECTION_LANES.lane_width * MAX_VISIBLE_LANES,
                item_height * visible_range.len() as f32,
            ),
        );

        gpui::canvas(
            |_, _, _| {},
            move |_, _, window, cx| {
                window.with_content_mask(
                    Some(gpui::ContentMask {
                        bounds: lanes_bounds,
                    }),
                    |window| {
                        window.paint_layer(|window| {
                            paint_commit_lines(
                                lines,
                                first_row,
                                item_height,
                                px(0.),
                                SECTION_LANES,
                                lanes_bounds,
                                window,
                                cx,
                            );
                            let background = cx.theme().colors().panel_background;
                            for (row, commit) in rows.iter().enumerate() {
                                let color = cx
                                    .theme()
                                    .accents()
                                    .color_for_index(commit.color_idx as u32);
                                let center_x =
                                    SECTION_LANES.center_x(lanes_bounds, commit.lane as f32);
                                let center_y =
                                    to_row_center(row, item_height, px(0.), lanes_bounds);
                                if head_sha == Some(commit.data.sha) {
                                    fill_circle(
                                        center_x,
                                        center_y,
                                        HEAD_NODE_RADIUS,
                                        color,
                                        window,
                                    );
                                    fill_circle(
                                        center_x,
                                        center_y,
                                        HEAD_NODE_RADIUS - px(2.0),
                                        background,
                                        window,
                                    );
                                } else {
                                    fill_circle(center_x, center_y, NODE_RADIUS, color, window);
                                }
                            }
                        });
                    },
                );
            },
        )
        .size_full()
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::{TestAppContext, VisualTestContext};
    use project::Project;
    use settings::SettingsStore;
    use std::path::Path;
    use workspace::MultiWorkspace;

    fn oid(digit: char) -> Oid {
        digit
            .to_string()
            .repeat(40)
            .parse()
            .expect("digit should make a valid sha")
    }

    fn commit(sha: char, parents: &[char], ref_names: &[&str]) -> Arc<InitialGraphCommitData> {
        Arc::new(InitialGraphCommitData {
            sha: oid(sha),
            parents: parents.iter().copied().map(oid).collect(),
            ref_names: ref_names
                .iter()
                .map(|name| SharedString::from(name.to_string()))
                .collect(),
        })
    }

    async fn setup(
        commits: Vec<Arc<InitialGraphCommitData>>,
        cx: &mut TestAppContext,
    ) -> (Arc<FakeFs>, Entity<GraphSection>, &mut VisualTestContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            language_model::init(cx);
            editor::init(cx);
            crate::init(cx);
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            serde_json::json!({ ".git": {}, "file.txt": "content" }),
        )
        .await;
        fs.set_head_for_repo(
            Path::new("/project/.git"),
            &[("file.txt", "content".into())],
            oid('1').to_string(),
        );
        fs.set_graph_commits(Path::new("/project/.git"), commits);

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();
        let repository = project.read_with(cx, |project, cx| project.active_repository(cx));
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().downgrade());
        let section = cx.new(|cx| {
            let mut section = GraphSection::new(GraphSectionState::default(), workspace, cx);
            section.set_repository(repository, cx);
            section
        });
        (fs, section, cx)
    }

    fn draw(section: &Entity<GraphSection>, cx: &mut VisualTestContext) {
        // The first frame starts loading, and the next one shows the result.
        for _ in 0..3 {
            cx.run_until_parked();
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(360.), px(600.)),
                |_, _| section.clone().into_any_element(),
            );
        }
        cx.run_until_parked();
    }

    fn shas(section: &Entity<GraphSection>, cx: &mut VisualTestContext) -> Vec<Oid> {
        section.read_with(cx, |section, _| {
            section
                .graph_data
                .commits
                .iter()
                .map(|commit| commit.data.sha)
                .collect()
        })
    }

    #[gpui::test]
    async fn test_rows_reserve_space_for_their_own_lanes(cx: &mut TestAppContext) {
        // A branch commit (1) and a main commit (2) that both start from 3.
        let (_fs, section, cx) = setup(
            vec![
                commit('1', &['3'], &["HEAD -> feature"]),
                commit('2', &['3'], &["origin/main"]),
                commit('3', &['4'], &[]),
                commit('4', &[], &[]),
            ],
            cx,
        )
        .await;
        draw(&section, cx);

        assert_eq!(shas(&section, cx), ['1', '2', '3', '4'].map(oid).to_vec());
        section.read_with(cx, |section, _| {
            let lanes = section
                .graph_data
                .commits
                .iter()
                .map(|commit| commit.occupied_lanes)
                .collect::<Vec<_>>();
            assert_eq!(lanes, vec![1, 2, 2, 1]);
            assert!(!section.is_loading);
        });
    }

    #[gpui::test]
    async fn test_scope_changes_reload_without_duplicating_rows(cx: &mut TestAppContext) {
        let (_fs, section, cx) = setup(
            vec![
                commit('1', &['2'], &["HEAD -> main"]),
                commit('2', &[], &[]),
            ],
            cx,
        )
        .await;
        draw(&section, cx);
        section.read_with(cx, |section, _| {
            assert!(matches!(
                &section.loaded_source,
                Some(LogSource::Refs(refs)) if refs.first().is_some_and(|name| name == "HEAD")
            ));
        });

        section.update(cx, |section, cx| {
            section.set_scope(GraphScope::AllBranches, cx);
            assert_eq!(
                section.loaded_source, None,
                "the section should wait for the other source"
            );
            assert_eq!(section.graph_data.commits.len(), 2, "old rows stay visible");
        });
        draw(&section, cx);
        section.read_with(cx, |section, _| {
            assert_eq!(section.loaded_source, Some(LogSource::All));
        });
        assert_eq!(shas(&section, cx), ['1', '2'].map(oid).to_vec());
    }

    #[gpui::test]
    async fn test_new_commit_appears(cx: &mut TestAppContext) {
        let (fs, section, cx) = setup(vec![commit('1', &[], &["HEAD -> main"])], cx).await;
        draw(&section, cx);
        assert_eq!(shas(&section, cx), vec![oid('1')]);

        fs.set_graph_commits(
            Path::new("/project/.git"),
            vec![
                commit('2', &['1'], &["HEAD -> main"]),
                commit('1', &[], &[]),
            ],
        );
        fs.set_head_for_repo(
            Path::new("/project/.git"),
            &[("file.txt", "content".into())],
            oid('2').to_string(),
        );
        draw(&section, cx);
        assert_eq!(shas(&section, cx), ['2', '1'].map(oid).to_vec());
        section.read_with(cx, |section, cx| {
            assert_eq!(section.head_sha(cx), Some(oid('2')));
        });
    }
}
