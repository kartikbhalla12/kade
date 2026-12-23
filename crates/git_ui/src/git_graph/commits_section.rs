use super::graph_section::{MAX_WINDOW_FRACTION, MIN_HEIGHT};
use super::*;
use crate::{
    branch_diff::BranchDiff,
    git_panel::{
        commit_history_log_source, file_name_with_folder, git_remote_for_repository, status_letter,
    },
    issue_links::linked_subject,
};
use collections::HashSet;
use git::{
    repository::{CommitData, UpstreamTracking},
    status::{DiffTreeType, TreeDiffStatus},
};
use serde::{Deserialize, Serialize};

const DEFAULT_HEIGHT: Pixels = px(280.0);
const ROW_HEIGHT: Rems = rems(1.5);
const INDENT: Rems = rems(1.);
// The guide under a commit lines up with its chevron, and the guides under
// folders with their icons, one indent further each.
const GUIDE_LEFT_OFFSET: Rems = rems(1.);
const FILES_LEFT_PADDING: Rems = rems(1.5625);
// Git's well-known empty tree, which the first commit is compared with.
const EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const EMPTY_TREE_SHA256: &str = "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct CommitsSectionState {
    pub(crate) expanded: bool,
    height: f32,
    files_view: ChangedFilesViewMode,
}

impl Default for CommitsSectionState {
    fn default() -> Self {
        Self {
            expanded: false,
            height: DEFAULT_HEIGHT.into(),
            files_view: ChangedFilesViewMode::default(),
        }
    }
}

pub(crate) enum CommitsSectionEvent {
    StateChanged,
}

struct DraggedCommitsSectionEdge;

struct ListedCommit {
    sha: Oid,
    parent: Option<Oid>,
}

enum CommitFiles {
    Loading,
    Loaded(Vec<ChangedFileEntry>),
    Failed,
}

enum Row {
    Upstream,
    Compare,
    Commit(usize),
    Message {
        text: &'static str,
    },
    Directory {
        sha: Oid,
        directory: ChangedFileDirectoryEntry,
    },
    File {
        sha: Oid,
        file: ChangedFileEntry,
        depth: usize,
        /// Shown in the list view, as the tree already shows folders.
        folder: Option<SharedString>,
    },
}

impl Row {
    fn depth(&self) -> usize {
        match self {
            Row::Upstream | Row::Compare | Row::Commit(_) => 0,
            Row::Message { .. } => 1,
            Row::Directory { directory, .. } => directory.depth + 1,
            Row::File { depth, .. } => depth + 1,
        }
    }
}

/// The current branch's commits, each of which expands to the files it changed.
pub(crate) struct CommitsSection {
    state: CommitsSectionState,
    max_window_fraction: f32,
    workspace: WeakEntity<Workspace>,
    base_branch: Option<SharedString>,
    /// Commits that are on no remote.
    unpushed: HashSet<Oid>,
    repository: Option<Entity<Repository>>,
    commits: Vec<ListedCommit>,
    /// The source `commits` was loaded from. `None` once it is outdated, in
    /// which case the old rows stay visible until new ones arrive.
    loaded_source: Option<LogSource>,
    error: Option<SharedString>,
    expanded_commits: HashSet<Oid>,
    expanded_dirs: HashMap<Oid, HashMap<RepoPath, bool>>,
    files: HashMap<Oid, CommitFiles>,
    rows: Vec<Row>,
    selected: Option<(Oid, Option<RepoPath>)>,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    open_commit_task: Option<Task<Option<()>>>,
    _load_unpushed_task: Option<Task<()>>,
    _repository_subscription: Option<Subscription>,
    _graph_section_subscription: Subscription,
}

impl EventEmitter<CommitsSectionEvent> for CommitsSection {}

impl CommitsSection {
    pub(crate) fn new(
        state: CommitsSectionState,
        workspace: WeakEntity<Workspace>,
        graph_section: Entity<GraphSection>,
        cx: &mut Context<Self>,
    ) -> Self {
        // The graph section works out the base branch.
        let graph_section_subscription = cx.observe(&graph_section, |this, graph_section, cx| {
            let base_branch = graph_section.read(cx).base_branch().cloned();
            if this.base_branch != base_branch {
                this.base_branch = base_branch;
                this.rebuild_rows(cx);
            }
        });
        let base_branch = graph_section.read(cx).base_branch().cloned();
        Self {
            state,
            max_window_fraction: MAX_WINDOW_FRACTION,
            workspace,
            base_branch,
            unpushed: HashSet::default(),
            repository: None,
            commits: Vec::new(),
            loaded_source: None,
            error: None,
            expanded_commits: HashSet::default(),
            expanded_dirs: HashMap::default(),
            files: HashMap::default(),
            rows: Vec::new(),
            selected: None,
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            context_menu: None,
            open_commit_task: None,
            _load_unpushed_task: None,
            _repository_subscription: None,
            _graph_section_subscription: graph_section_subscription,
        }
    }

    pub(crate) fn state(&self) -> &CommitsSectionState {
        &self.state
    }

    pub(crate) fn set_max_window_fraction(&mut self, fraction: f32, cx: &mut Context<Self>) {
        if self.max_window_fraction == fraction {
            return;
        }
        self.max_window_fraction = fraction;
        cx.notify();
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
        self.commits.clear();
        self.loaded_source = None;
        self.expanded_commits.clear();
        self.expanded_dirs.clear();
        self.files.clear();
        self.selected = None;
        self.context_menu = None;
        self.open_commit_task = None;
        self.unpushed.clear();
        self.load_unpushed(cx);
        self.rebuild_rows(cx);
    }

    fn load_unpushed(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.repository.as_ref() else {
            self._load_unpushed_task = None;
            return;
        };
        let unpushed = repository.update(cx, |repository, _| repository.unpushed_commits());
        self._load_unpushed_task = Some(cx.spawn(async move |this, cx| {
            // A repository without commits has nothing to list.
            let unpushed = unpushed.await.ok().and_then(Result::ok).unwrap_or_default();
            this.update(cx, |this, cx| {
                this.unpushed = unpushed.into_iter().collect();
                cx.notify();
            })
            .ok();
        }));
    }

    fn on_repository_event(
        &mut self,
        _: Entity<Repository>,
        event: &RepositoryEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            RepositoryEvent::GraphEvent(_, _) => cx.notify(),
            RepositoryEvent::HeadChanged
            | RepositoryEvent::BranchListChanged
            | RepositoryEvent::TagsChanged => {
                self.loaded_source = None;
                self.load_unpushed(cx);
                self.rebuild_rows(cx);
            }
            _ => {}
        }
    }

    fn sync_commits(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        let Some(source) = commit_history_log_source(&repository, cx) else {
            return;
        };
        let is_outdated = self.loaded_source.as_ref() != Some(&source);
        let previous_count = self.commits.len();
        repository.update(cx, |repository, cx| {
            let response =
                repository.graph_data(source.clone(), LogOrder::default(), 0..usize::MAX, cx);
            self.error = response.error;
            if is_outdated {
                if response.commits.is_empty() && response.is_loading {
                    return;
                }
                self.commits.clear();
                self.loaded_source = Some(source);
            }
            self.commits.extend(
                response
                    .commits
                    .iter()
                    .skip(self.commits.len())
                    .map(|commit| ListedCommit {
                        sha: commit.sha,
                        parent: commit.parents.first().copied(),
                    }),
            );
        });
        if is_outdated || self.commits.len() != previous_count {
            self.rebuild_rows(cx);
        }
    }

    fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        let mut rows = Vec::with_capacity(self.commits.len() + 2);
        if let Some(repository) = &self.repository
            && repository.read(cx).branch.is_some()
        {
            rows.push(Row::Upstream);
            if self.base_branch.is_some() {
                rows.push(Row::Compare);
            }
        }
        let no_toggled_dirs = HashMap::default();
        for (index, commit) in self.commits.iter().enumerate() {
            rows.push(Row::Commit(index));
            let sha = commit.sha;
            if !self.expanded_commits.contains(&sha) {
                continue;
            }
            match self.files.get(&sha) {
                None | Some(CommitFiles::Loading) => rows.push(Row::Message {
                    text: "Loading files…",
                }),
                Some(CommitFiles::Failed) => rows.push(Row::Message {
                    text: "Could not load the files",
                }),
                Some(CommitFiles::Loaded(files)) if files.is_empty() => rows.push(Row::Message {
                    text: "No changed files",
                }),
                Some(CommitFiles::Loaded(files)) if !self.state.files_view.is_tree() => {
                    let mut files = files.clone();
                    files.sort_by(|a, b| a.repo_path.cmp(&b.repo_path));
                    rows.extend(files.into_iter().map(|file| {
                        let folder = (!file.dir_path.is_empty()).then(|| file.dir_path.clone());
                        Row::File {
                            sha,
                            file,
                            depth: 0,
                            folder,
                        }
                    }));
                }
                Some(CommitFiles::Loaded(files)) => {
                    let expanded_dirs = self.expanded_dirs.get(&sha).unwrap_or(&no_toggled_dirs);
                    rows.extend(
                        build_changed_file_tree_entries(files.clone(), expanded_dirs)
                            .into_iter()
                            .map(|entry| match entry {
                                ChangedFileTreeEntry::Directory(directory) => {
                                    Row::Directory { sha, directory }
                                }
                                ChangedFileTreeEntry::File(file) => Row::File {
                                    sha,
                                    file: file.entry,
                                    depth: file.depth,
                                    folder: None,
                                },
                            }),
                    );
                }
            }
        }
        self.rows = rows;
        cx.notify();
    }

    fn toggle_expanded(&mut self, cx: &mut Context<Self>) {
        self.state.expanded = !self.state.expanded;
        cx.emit(CommitsSectionEvent::StateChanged);
        cx.notify();
    }

    fn toggle_files_view(&mut self, cx: &mut Context<Self>) {
        self.state.files_view = self.state.files_view.toggled();
        self.rebuild_rows(cx);
        cx.emit(CommitsSectionEvent::StateChanged);
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.expanded_commits.clear();
        self.rebuild_rows(cx);
        self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn toggle_commit(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(commit) = self.commits.get(index) else {
            return;
        };
        let sha = commit.sha;
        let parent = commit.parent;
        if !self.expanded_commits.remove(&sha) {
            self.expanded_commits.insert(sha);
            if !matches!(
                self.files.get(&sha),
                Some(CommitFiles::Loading | CommitFiles::Loaded(_))
            ) {
                self.load_files(sha, parent, cx);
            }
        }
        self.rebuild_rows(cx);
    }

    fn load_files(&mut self, sha: Oid, parent: Option<Oid>, cx: &mut Context<Self>) {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        let head = sha.to_string();
        let base = parent.map_or_else(
            || {
                if head.len() == EMPTY_TREE_SHA256.len() {
                    EMPTY_TREE_SHA256.to_string()
                } else {
                    EMPTY_TREE_SHA1.to_string()
                }
            },
            |parent| parent.to_string(),
        );
        self.files.insert(sha, CommitFiles::Loading);
        let diff = repository.update(cx, |repository, cx| {
            repository.diff_tree(
                DiffTreeType::Since {
                    base: base.into(),
                    head: head.into(),
                },
                cx,
            )
        });
        cx.spawn(async move |this, cx| {
            let files = match diff.await.ok().and_then(ResultExt::log_err) {
                Some(diff) => CommitFiles::Loaded(
                    diff.entries
                        .into_iter()
                        .map(|(path, status)| {
                            let status = match status {
                                TreeDiffStatus::Added => StatusCode::Added,
                                TreeDiffStatus::Modified { .. } => StatusCode::Modified,
                                TreeDiffStatus::Deleted { .. } => StatusCode::Deleted,
                            };
                            ChangedFileEntry::new(path, status)
                        })
                        .collect(),
                ),
                None => CommitFiles::Failed,
            };
            this.update(cx, |this, cx| {
                // The repository may have changed while this was loading.
                if this.repository.as_ref() == Some(&repository) {
                    this.files.insert(sha, files);
                    this.rebuild_rows(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn toggle_directory(
        &mut self,
        sha: Oid,
        path: RepoPath,
        expanded: bool,
        cx: &mut Context<Self>,
    ) {
        self.expanded_dirs
            .entry(sha)
            .or_default()
            .insert(path, expanded);
        self.rebuild_rows(cx);
    }

    fn open_commit(
        &mut self,
        sha: Oid,
        file: Option<RepoPath>,
        keep_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository.as_ref() else {
            return;
        };
        self.selected = Some((sha, file.clone()));
        // Replacing the task drops a diff that is still loading, so clicking
        // through files quickly always ends on the last one clicked.
        self.open_commit_task = Some(CommitView::open_task(
            sha.to_string(),
            repository.downgrade(),
            self.workspace.clone(),
            CommitViewOptions {
                file_filter: file,
                preview: !keep_open,
                ..Default::default()
            },
            window,
            cx,
        ));
        cx.notify();
    }

    fn compare_with(
        &mut self,
        base_ref: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        self.workspace
            .update(cx, |workspace, cx| {
                let project = workspace.project().clone();
                BranchDiff::deploy_branch_diff_with_base_ref(
                    workspace, project, repository, base_ref, None, None, window, cx,
                );
            })
            .log_err();
    }

    fn deploy_context_menu(
        &mut self,
        sha: Oid,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu = commit_context_menu(
            CommitContextMenuData {
                sha,
                tag_names: Vec::new(),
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
        self.selected = Some((sha, None));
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
        let branch_name = self
            .repository
            .as_ref()
            .and_then(|repository| repository.read(cx).branch.as_ref())
            .map(|branch| branch.name().to_string());

        h_flex()
            .flex_none()
            .w_full()
            .h(rems(1.75))
            .pl_2p5()
            .pr_1()
            .gap_1()
            .child(
                h_flex()
                    .id("commits-section-toggle")
                    .flex_1()
                    .min_w_0()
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
                        Label::new("Commits")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .when_some(branch_name.filter(|_| expanded), |this, branch_name| {
                        this.child(
                            div().min_w_0().child(
                                Label::new(branch_name)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Placeholder)
                                    .truncate(),
                            ),
                        )
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_expanded(cx))),
            )
            .when(expanded, |this| {
                let is_tree = self.state.files_view.is_tree();
                this.child(
                    IconButton::new("commits-section-files-view", IconName::ListTree)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .toggle_state(is_tree)
                        .tooltip(Tooltip::text(if is_tree {
                            "View Files as List"
                        } else {
                            "View Files as Tree"
                        }))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_files_view(cx))),
                )
            })
            .when(expanded && !self.expanded_commits.is_empty(), |this| {
                this.child(
                    IconButton::new("commits-section-collapse", IconName::ListCollapse)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .tooltip(Tooltip::text("Collapse All Commits"))
                        .on_click(cx.listener(|this, _, _, cx| this.collapse_all(cx))),
                )
            })
    }

    fn row(&self, id: impl Into<ElementId>, is_selected: bool, cx: &App) -> Stateful<Div> {
        let colors = cx.theme().colors();
        h_flex()
            .id(id)
            .relative()
            .h(ROW_HEIGHT)
            .w_full()
            .pl_2p5()
            .pr_2()
            .gap_1p5()
            .cursor_pointer()
            .rounded_md()
            .when(is_selected, |this| this.bg(colors.ghost_element_selected))
            .hover(|style| style.bg(colors.ghost_element_hover))
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(repository) = self.repository.clone() else {
            return Vec::new();
        };
        let remote = git_remote_for_repository(&repository, cx);
        range
            .filter_map(|row_index| {
                Some(match self.rows.get(row_index)? {
                    Row::Upstream => self.render_upstream(row_index, &repository, cx),
                    Row::Compare => self.render_compare(row_index, cx)?,
                    Row::Commit(index) => {
                        let sha = self.commits.get(*index)?.sha;
                        let data = repository.update(cx, |repository, cx| {
                            match repository.fetch_commit_data(sha, false, cx) {
                                CommitDataState::Loaded(data) => Some(data.clone()),
                                CommitDataState::Loading(_) => None,
                            }
                        });
                        self.render_commit(
                            row_index,
                            *index,
                            sha,
                            data,
                            self.unpushed.contains(&sha),
                            remote.as_ref(),
                            window,
                            cx,
                        )
                    }
                    Row::Message { text } => h_flex()
                        .h(ROW_HEIGHT)
                        .pl(FILES_LEFT_PADDING)
                        .child(
                            Label::new(*text)
                                .size(LabelSize::Small)
                                .color(Color::Placeholder),
                        )
                        .into_any_element(),
                    Row::Directory { sha, directory } => {
                        self.render_directory(row_index, *sha, directory, cx)
                    }
                    Row::File {
                        sha,
                        file,
                        depth,
                        folder,
                    } => self.render_file(row_index, *sha, file, *depth, folder.clone(), cx),
                })
            })
            .collect()
    }

    fn render_upstream(
        &self,
        row_index: usize,
        repository: &Entity<Repository>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let upstream = repository
            .read(cx)
            .branch
            .as_ref()
            .and_then(|branch| branch.upstream.as_ref());
        let push = || git::Push.boxed_clone();
        let (icon, color, text, action) = match upstream {
            None => (
                IconName::Warning,
                Color::Warning,
                "Not published yet".to_string(),
                Some(("Publish Branch", push())),
            ),
            Some(upstream) => {
                let name = upstream
                    .ref_name
                    .strip_prefix("refs/remotes/")
                    .unwrap_or(&upstream.ref_name);
                match &upstream.tracking {
                    UpstreamTracking::Gone => (
                        IconName::Warning,
                        Color::Warning,
                        format!("Missing upstream branch {name}"),
                        Some(("Publish Branch Again", push())),
                    ),
                    UpstreamTracking::Tracked(status) => match (status.ahead, status.behind) {
                        (0, 0) => (
                            IconName::Check,
                            Color::Muted,
                            format!("Up to date with {name}"),
                            None,
                        ),
                        (ahead, 0) => (
                            IconName::ArrowUp,
                            Color::Accent,
                            format!("{ahead} to push to {name}"),
                            Some(("Push", push())),
                        ),
                        (0, behind) => (
                            IconName::ArrowDown,
                            Color::Accent,
                            format!("{behind} to pull from {name}"),
                            Some(("Pull", git::Pull.boxed_clone())),
                        ),
                        (ahead, behind) => (
                            IconName::ArrowDown,
                            Color::Accent,
                            format!("{behind} to pull, {ahead} to push, {name}"),
                            Some(("Sync", git::Sync.boxed_clone())),
                        ),
                    },
                }
            }
        };

        self.row(("commits-section-upstream", row_index), false, cx)
            .when(action.is_none(), |this| this.cursor_default())
            .child(Icon::new(icon).size(IconSize::Small).color(color))
            .child(
                div()
                    .min_w_0()
                    .child(Label::new(text).size(LabelSize::Small).truncate()),
            )
            .when_some(action, |this, (label, action)| {
                let tooltip_action = action.boxed_clone();
                this.tooltip(move |_, cx| Tooltip::for_action(label, tooltip_action.as_ref(), cx))
                    .on_click(move |_, window, cx| {
                        window.dispatch_action(action.boxed_clone(), cx);
                    })
            })
            .into_any_element()
    }

    fn render_compare(&self, row_index: usize, cx: &Context<Self>) -> Option<AnyElement> {
        let base = self.base_branch.clone()?;
        Some(
            self.row(("commits-section-compare", row_index), false, cx)
                .child(
                    Icon::new(IconName::Diff)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    div().min_w_0().child(
                        Label::new(format!("Compare with {base}"))
                            .size(LabelSize::Small)
                            .truncate(),
                    ),
                )
                .tooltip(Tooltip::text(format!(
                    "Show everything this branch changed since {base}"
                )))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.compare_with(base.clone(), window, cx);
                }))
                .into_any_element(),
        )
    }

    fn render_commit(
        &self,
        row_index: usize,
        index: usize,
        sha: Oid,
        data: Option<Arc<CommitData>>,
        is_unpushed: bool,
        remote: Option<&GitRemote>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_expanded = self.expanded_commits.contains(&sha);
        let is_selected = self.selected == Some((sha, None));
        let group_name = SharedString::from(format!("commits-section-commit-{row_index}"));
        let sha_text = SharedString::from(sha.to_string());
        let avatar = CommitAvatar::new(
            &sha_text,
            data.as_ref().map(|data| data.author_email.clone()),
            remote,
        )
        .size(rems(0.875))
        .render(window, cx);

        let (subject, byline, tooltip_meta) = match &data {
            Some(data) => {
                let time = format_timestamp(data.commit_timestamp, GitDateStyle::Relative, cx);
                let byline = format!("{}, {time}", data.author_name);
                let mut meta = format!("{byline} • {}", sha.display_short());
                if is_unpushed {
                    meta.push_str("\nNot pushed yet");
                }
                (data.subject.clone(), byline, meta)
            }
            None => ("Loading…".into(), String::new(), sha.display_short()),
        };
        let tooltip_title = subject.clone();
        let permalink = remote.map(|remote| {
            remote
                .host
                .build_commit_permalink(
                    &ParsedGitRemote {
                        owner: remote.owner.as_ref().into(),
                        repo: remote.repo.as_ref().into(),
                    },
                    BuildCommitPermalinkParams { sha: &sha_text },
                )
                .to_string()
        });
        let host_name = remote.map(|remote| remote.host.name());

        let actions = h_flex()
            .absolute()
            .top_0()
            .right_0()
            .h_full()
            .px_1()
            .bg(cx
                .theme()
                .colors()
                .panel_background
                .blend(cx.theme().colors().ghost_element_hover))
            .visible_on_hover(group_name.clone())
            .child(
                IconButton::new(("commit-open-changes", row_index), IconName::FileDiff)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .tooltip(Tooltip::text("Open Changes"))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.open_commit(sha, None, event.click_count() > 1, window, cx);
                    })),
            )
            .child(
                IconButton::new(("commit-compare", row_index), IconName::Diff)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .tooltip(Tooltip::text("Compare with Working Tree"))
                    .on_click(cx.listener({
                        let sha_text = sha_text.clone();
                        move |this, _, window, cx| {
                            this.compare_with(sha_text.clone(), window, cx);
                        }
                    })),
            )
            .child(
                IconButton::new(("commit-copy-sha", row_index), IconName::Copy)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .tooltip(Tooltip::text("Copy SHA"))
                    .on_click({
                        let sha_text = sha_text.to_string();
                        move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(sha_text.clone()));
                        }
                    }),
            )
            .when_some(permalink.zip(host_name), |this, (permalink, host_name)| {
                this.child(
                    IconButton::new(("commit-open-remote", row_index), IconName::ArrowUpRight)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .disabled(is_unpushed)
                        .tooltip(Tooltip::text(if is_unpushed {
                            "Not pushed yet".to_string()
                        } else {
                            format!("Open on {host_name}")
                        }))
                        .on_click(move |_, _, cx| cx.open_url(&permalink)),
                )
            });

        self.row(("commits-section-row", row_index), is_selected, cx)
            .group(group_name)
            .child(
                Icon::new(if is_expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(IconSize::XSmall)
                .color(Color::Muted),
            )
            .child(div().flex_none().child(avatar))
            .child(div().flex_1().min_w_0().child(linked_subject(
                ("commits-section-issue", row_index),
                subject,
                LabelSize::Small,
                false,
                cx,
            )))
            .when(is_unpushed, |this| {
                this.child(
                    Icon::new(IconName::ArrowUp)
                        .size(IconSize::XSmall)
                        .color(Color::Accent),
                )
            })
            .when(!byline.is_empty(), |this| {
                this.child(
                    div().flex_none().max_w(rems(8.)).child(
                        Label::new(byline)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate(),
                    ),
                )
            })
            .when(self.context_menu.is_none(), |this| {
                this.tooltip(move |_, cx| {
                    Tooltip::with_meta(tooltip_title.clone(), None, tooltip_meta.clone(), cx)
                })
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                // Ignore the second half of a double click, which would undo the first.
                if event.click_count() == 1 {
                    this.selected = Some((sha, None));
                    this.toggle_commit(index, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.deploy_context_menu(sha, event.position, window, cx);
                }),
            )
            .child(actions)
            .into_any_element()
    }

    fn render_directory(
        &self,
        row_index: usize,
        sha: Oid,
        directory: &ChangedFileDirectoryEntry,
        cx: &Context<Self>,
    ) -> AnyElement {
        let expanded = directory.expanded;
        let path = directory.path.clone();
        let icon = FileIcons::get_folder_icon(expanded, path.as_std_path(), cx)
            .map(Icon::from_path)
            .unwrap_or_else(|| {
                Icon::new(if expanded {
                    IconName::FolderOpen
                } else {
                    IconName::Folder
                })
            });
        self.row(("commits-section-directory", row_index), false, cx)
            .pl(FILES_LEFT_PADDING + INDENT * directory.depth as f32)
            .child(icon.size(IconSize::Small).color(Color::Muted))
            .child(
                div().min_w_0().child(
                    Label::new(directory.name.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                ),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_directory(sha, path.clone(), !expanded, cx);
            }))
            .into_any_element()
    }

    fn render_file(
        &self,
        row_index: usize,
        sha: Oid,
        file: &ChangedFileEntry,
        depth: usize,
        folder: Option<SharedString>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (letter, _, color) = status_letter(file.status, None);
        let path = file.repo_path.clone();
        let is_selected = self
            .selected
            .as_ref()
            .is_some_and(|(selected_sha, selected_path)| {
                *selected_sha == sha && selected_path.as_ref() == Some(&path)
            });
        let icon = FileIcons::get_icon(path.as_std_path(), cx)
            .map(Icon::from_path)
            .unwrap_or_else(|| Icon::new(IconName::File));
        self.row(("commits-section-file", row_index), is_selected, cx)
            .pl(FILES_LEFT_PADDING + INDENT * depth as f32)
            .child(icon.size(IconSize::Small).color(Color::Muted))
            .child(
                div().flex_1().min_w_0().child(file_name_with_folder(
                    Label::new(file.file_name.clone())
                        .size(LabelSize::Small)
                        .when(file.status.is_deleted(), |label| {
                            label.strikethrough().color(Color::Disabled)
                        }),
                    folder,
                )),
            )
            .child(Label::new(letter).size(LabelSize::Small).color(color))
            .tooltip(Tooltip::text(path.as_unix_str().to_string()))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.open_commit(sha, Some(path.clone()), event.click_count() > 1, window, cx);
            }))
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
        let Some(repository) = &self.repository else {
            return placeholder("No repository found".into());
        };
        if repository.read(cx).head_commit.is_none() {
            return placeholder("No commits yet".into());
        }
        if self.commits.is_empty() {
            return match &self.error {
                Some(error) => placeholder(format!("Failed to load commits: {error}").into()),
                None => placeholder("Loading commits…".into()),
            };
        }
        div()
            .size_full()
            .child(
                uniform_list(
                    "commits-section-rows",
                    self.rows.len(),
                    cx.processor(Self::render_rows),
                )
                .size_full()
                .with_decoration(
                    ui::indent_guides(
                        INDENT.to_pixels(window.rem_size()),
                        IndentGuideColors::panel(cx),
                    )
                    .with_left_offset(GUIDE_LEFT_OFFSET.to_pixels(window.rem_size()))
                    .with_compute_indents_fn(
                        cx.entity(),
                        |this, range, _, _| {
                            range
                                .map(|index| this.rows.get(index).map_or(0, Row::depth))
                                .collect()
                        },
                    ),
                )
                .track_scroll(&self.scroll_handle),
            )
            .vertical_scrollbar_for(&self.scroll_handle, window, cx)
            .into_any_element()
    }

    fn resize(&mut self, event: &DragMoveEvent<DraggedCommitsSectionEdge>, window: &Window) {
        let height = event.bounds.bottom() - event.event.position.y;
        let max_height = (window.viewport_size().height * self.max_window_fraction).max(MIN_HEIGHT);
        self.state.height = height.clamp(MIN_HEIGHT, max_height).into();
    }
}

impl Focusable for CommitsSection {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for CommitsSection {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let expanded = self.state.expanded;
        if expanded {
            self.sync_commits(cx);
        }

        v_flex()
            .id("git-panel-commits-section")
            .relative()
            .flex_none()
            .w_full()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .track_focus(&self.focus_handle)
            .when(expanded, |this| {
                this.h(px(self.state.height))
                    .max_h(window.viewport_size().height * self.max_window_fraction)
                    .on_drag_move::<DraggedCommitsSectionEdge>(cx.listener(
                        |this, event, window, cx| {
                            this.resize(event, window);
                            cx.emit(CommitsSectionEvent::StateChanged);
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
                        .id("commits-section-resize-handle")
                        .absolute()
                        .top(px(-3.0))
                        .left_0()
                        .w_full()
                        .h(px(6.0))
                        .cursor_row_resize()
                        .on_drag(DraggedCommitsSectionEdge, |_, _, _, cx| cx.new(|_| Empty)),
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

    fn describe(section: &CommitsSection) -> Vec<String> {
        section
            .rows
            .iter()
            .map(|row| match row {
                Row::Upstream => "upstream".into(),
                Row::Compare => "compare".into(),
                Row::Commit(index) => format!("commit {index}"),
                Row::Message { text } => text.to_string(),
                Row::Directory { directory, .. } => format!("{}/", directory.name),
                Row::File {
                    file,
                    depth,
                    folder,
                    ..
                } => format!(
                    "{depth} {} {}{}",
                    file.file_name,
                    status_letter(file.status, None).0,
                    folder
                        .as_ref()
                        .map(|folder| format!(" in {folder}"))
                        .unwrap_or_default()
                ),
            })
            .collect()
    }

    fn draw(section: &Entity<CommitsSection>, cx: &mut VisualTestContext) {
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

    #[gpui::test]
    async fn test_commits_expand_to_their_files(cx: &mut TestAppContext) {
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
            serde_json::json!({ ".git": {}, "src": { "changed.rs": "new" } }),
        )
        .await;
        let dot_git = Path::new("/project/.git");
        // The fake repository lists the same changes for every commit.
        fs.set_merge_base_content_for_repo(
            dot_git,
            &[
                ("src/changed.rs", "old".into()),
                ("removed.rs", "old".into()),
                ("src/removed.rs", "old".into()),
            ],
        );
        fs.set_head_for_repo(
            dot_git,
            &[("src/changed.rs", "new".into()), ("added.rs", "new".into())],
            oid('1').to_string(),
        );
        fs.set_graph_commits(
            dot_git,
            [('1', Some('2')), ('2', None)]
                .into_iter()
                .map(|(sha, parent)| {
                    Arc::new(InitialGraphCommitData {
                        sha: oid(sha),
                        parents: parent.map(oid).into_iter().collect(),
                        ref_names: Vec::new(),
                    })
                })
                .collect(),
        );

        let project = Project::test(fs, [Path::new("/project")], cx).await;
        cx.run_until_parked();
        let repository = project.read_with(cx, |project, cx| project.active_repository(cx));
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().downgrade());
        let graph_section =
            cx.new(|cx| GraphSection::new(GraphSectionState::default(), workspace.clone(), cx));
        let section = cx.new(|cx| {
            let state = CommitsSectionState {
                expanded: true,
                ..Default::default()
            };
            let mut section = CommitsSection::new(state, workspace, graph_section, cx);
            section.set_repository(repository, cx);
            section
        });
        draw(&section, cx);
        section.read_with(cx, |section, _| {
            assert!(
                describe(section).ends_with(&["commit 0".into(), "commit 1".into()]),
                "{:?}",
                describe(section)
            );
        });

        section.update(cx, |section, cx| {
            section.toggle_commit(1, cx);
            assert_eq!(
                describe(section).last().map(String::as_str),
                Some("Loading files…")
            );
        });
        draw(&section, cx);
        section.update(cx, |section, cx| {
            assert!(
                describe(section).ends_with(&[
                    "commit 1".into(),
                    "src/".into(),
                    "1 changed.rs M".into(),
                    "1 removed.rs D".into(),
                    "0 added.rs A".into(),
                    "0 removed.rs D".into(),
                ]),
                "{:?}",
                describe(section)
            );
            section.toggle_directory(
                oid('2'),
                RepoPath::new("src").expect("path should be valid"),
                false,
                cx,
            );
            assert!(!describe(section).contains(&"1 changed.rs M".to_string()));

            section.toggle_files_view(cx);
            assert!(
                describe(section).ends_with(&[
                    "commit 1".into(),
                    "0 added.rs A".into(),
                    "0 removed.rs D".into(),
                    "0 changed.rs M in src".into(),
                    "0 removed.rs D in src".into(),
                ]),
                "{:?}",
                describe(section)
            );

            section.collapse_all(cx);
            assert_eq!(
                describe(section).last().map(String::as_str),
                Some("commit 1")
            );
        });
        draw(&section, cx);
    }
}
