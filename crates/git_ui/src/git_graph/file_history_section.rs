use super::graph_section::{MAX_WINDOW_FRACTION, MIN_HEIGHT};
use super::*;
use crate::{git_panel::git_remote_for_repository, issue_links::linked_subject};
use git::repository::{CommitData, FileRevision};
use serde::{Deserialize, Serialize};

const DEFAULT_HEIGHT: Pixels = px(200.0);
const ROW_HEIGHT: Rems = rems(1.5);
/// Skips files that are only passed through while switching tabs quickly.
const LOAD_DELAY: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct FileHistorySectionState {
    pub(crate) expanded: bool,
    height: f32,
}

impl Default for FileHistorySectionState {
    fn default() -> Self {
        Self {
            expanded: true,
            height: DEFAULT_HEIGHT.into(),
        }
    }
}

pub(crate) enum FileHistorySectionEvent {
    StateChanged,
}

struct DraggedFileHistorySectionEdge;

struct HistoryFile {
    repository: Entity<Repository>,
    path: RepoPath,
    project_path: ProjectPath,
}

enum History {
    Outdated,
    Loading,
    Loaded,
    Failed(SharedString),
}

/// The commits that changed the active file, newest first.
pub(crate) struct FileHistorySection {
    state: FileHistorySectionState,
    max_window_fraction: f32,
    workspace: WeakEntity<Workspace>,
    file: Option<HistoryFile>,
    history: History,
    revisions: Arc<[FileRevision]>,
    selected: Option<Oid>,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    open_commit_task: Option<Task<Option<()>>>,
    _load_task: Option<Task<()>>,
    _repository_subscriptions: Option<[Subscription; 2]>,
    _workspace_subscription: Subscription,
}

impl EventEmitter<FileHistorySectionEvent> for FileHistorySection {}

impl FileHistorySection {
    pub(crate) fn new(
        state: FileHistorySectionState,
        workspace: &Entity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let workspace_subscription = cx.subscribe(workspace, |this, workspace, event, cx| {
            if matches!(event, workspace::Event::ActiveItemChanged) {
                this.follow_active_file(&workspace, cx);
            }
        });
        // The workspace is still being updated while the panel is created.
        let weak_workspace = workspace.downgrade();
        let this = cx.weak_entity();
        cx.defer({
            let workspace = weak_workspace.clone();
            move |cx| {
                if let Some(workspace) = workspace.upgrade() {
                    this.update(cx, |this, cx| this.follow_active_file(&workspace, cx))
                        .ok();
                }
            }
        });
        Self {
            state,
            max_window_fraction: MAX_WINDOW_FRACTION,
            workspace: weak_workspace,
            file: None,
            history: History::Outdated,
            revisions: Arc::default(),
            selected: None,
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            context_menu: None,
            open_commit_task: None,
            _load_task: None,
            _repository_subscriptions: None,
            _workspace_subscription: workspace_subscription,
        }
    }

    pub(crate) fn state(&self) -> &FileHistorySectionState {
        &self.state
    }

    pub(crate) fn set_max_window_fraction(&mut self, fraction: f32, cx: &mut Context<Self>) {
        if self.max_window_fraction == fraction {
            return;
        }
        self.max_window_fraction = fraction;
        cx.notify();
    }

    fn follow_active_file(&mut self, workspace: &Entity<Workspace>, cx: &mut Context<Self>) {
        // Items without a file, such as the commit opened from this list, keep
        // the file that was active before them.
        let Some(project_path) = workspace
            .read(cx)
            .active_item(cx)
            .and_then(|item| item.project_path(cx))
        else {
            return;
        };
        let git_store = workspace.read(cx).project().read(cx).git_store().clone();
        let file = git_store
            .read(cx)
            .repository_and_path_for_project_path(&project_path, cx)
            .map(|(repository, path)| HistoryFile {
                repository,
                path,
                project_path,
            });
        let is_same_file = match (&self.file, &file) {
            (Some(old), Some(new)) => old.repository == new.repository && old.path == new.path,
            (None, None) => true,
            _ => false,
        };
        if is_same_file {
            return;
        }
        self._repository_subscriptions = file.as_ref().map(|file| {
            [
                cx.subscribe(&file.repository, Self::on_repository_event),
                // Commit messages arrive after the list of commits.
                cx.observe(&file.repository, |_, _, cx| cx.notify()),
            ]
        });
        self.file = file;
        self.revisions = Arc::default();
        self.selected = None;
        self.context_menu = None;
        self.open_commit_task = None;
        self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
        self.reload(cx);
    }

    fn on_repository_event(
        &mut self,
        _: Entity<Repository>,
        event: &RepositoryEvent,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, RepositoryEvent::HeadChanged) {
            self.reload(cx);
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.history = History::Outdated;
        self._load_task = None;
        self.load_if_needed(cx);
        cx.notify();
    }

    fn load_if_needed(&mut self, cx: &mut Context<Self>) {
        if !self.state.expanded || !matches!(self.history, History::Outdated) {
            return;
        }
        let Some(file) = &self.file else {
            return;
        };
        let repository = file.repository.downgrade();
        let path = file.path.clone();
        self.history = History::Loading;
        self._load_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOAD_DELAY).await;
            let Ok(revisions) =
                repository.update(cx, |repository, cx| repository.file_history(path, cx))
            else {
                return;
            };
            let revisions = revisions.await;
            this.update(cx, |this, cx| {
                match revisions {
                    Ok(revisions) => {
                        this.revisions = revisions.into();
                        this.history = History::Loaded;
                    }
                    Err(error) => {
                        this.revisions = Arc::default();
                        this.history = History::Failed(error.to_string().into());
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn toggle_expanded(&mut self, cx: &mut Context<Self>) {
        self.state.expanded = !self.state.expanded;
        self.load_if_needed(cx);
        cx.emit(FileHistorySectionEvent::StateChanged);
        cx.notify();
    }

    fn open_revision(
        &mut self,
        index: usize,
        keep_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(file), Some(revision)) = (&self.file, self.revisions.get(index)) else {
            return;
        };
        self.selected = Some(revision.sha);
        // Replacing the task drops a diff that is still loading, so clicking
        // through commits quickly always ends on the last one clicked.
        self.open_commit_task = Some(CommitView::open_task(
            revision.sha.to_string(),
            file.repository.downgrade(),
            self.workspace.clone(),
            CommitViewOptions {
                file_filter: Some(revision.path.clone()),
                revisions: Some(self.revisions.clone()),
                preview: !keep_open,
                ..Default::default()
            },
            window,
            cx,
        ));
        cx.notify();
    }

    fn open_in_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project_path) = self.file.as_ref().map(|file| file.project_path.clone()) else {
            return;
        };
        self.workspace
            .update(cx, |workspace, cx| {
                git_ui_core::open_file_history(workspace, &project_path, window, cx);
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
            self.file.as_ref().map(|file| file.repository.downgrade()),
            self.workspace.clone(),
            window,
            cx,
        );
        self.selected = Some(sha);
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
        let file_name = self
            .file
            .as_ref()
            .and_then(|file| file.path.file_name())
            .map(|name| name.to_string());

        h_flex()
            .flex_none()
            .w_full()
            .h(rems(1.75))
            .pl_2p5()
            .pr_1()
            .gap_1()
            .child(
                h_flex()
                    .id("file-history-section-toggle")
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
                        div().flex_none().child(
                            Label::new("File History")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                    )
                    .when_some(file_name.filter(|_| expanded), |this, file_name| {
                        this.child(
                            div().min_w_0().child(
                                Label::new(file_name)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Placeholder)
                                    .truncate(),
                            ),
                        )
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_expanded(cx))),
            )
            .when(expanded && self.file.is_some(), |this| {
                this.child(
                    IconButton::new("file-history-section-open", IconName::ArrowUpRight)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .tooltip(Tooltip::text("Open File History in a Tab"))
                        .on_click(cx.listener(|this, _, window, cx| this.open_in_tab(window, cx))),
                )
            })
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(repository) = self.file.as_ref().map(|file| file.repository.clone()) else {
            return Vec::new();
        };
        let remote = git_remote_for_repository(&repository, cx);
        range
            .filter_map(|index| {
                let sha = self.revisions.get(index)?.sha;
                let data = repository.update(cx, |repository, cx| {
                    match repository.fetch_commit_data(sha, false, cx) {
                        CommitDataState::Loaded(data) => Some(data.clone()),
                        CommitDataState::Loading(_) => None,
                    }
                });
                Some(self.render_revision(index, sha, data, remote.as_ref(), window, cx))
            })
            .collect()
    }

    fn render_revision(
        &self,
        index: usize,
        sha: Oid,
        data: Option<Arc<CommitData>>,
        remote: Option<&GitRemote>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sha_text = SharedString::from(sha.to_string());
        let avatar = CommitAvatar::new(
            &sha_text,
            data.as_ref().map(|data| data.author_email.clone()),
            remote,
        )
        .size(rems(0.875))
        .render(window, cx);
        let (subject, byline) = match &data {
            Some(data) => {
                let time = format_timestamp(data.commit_timestamp, GitDateStyle::Relative, cx);
                (
                    data.subject.clone(),
                    format!("{}, {time}", data.author_name),
                )
            }
            None => ("Loading…".into(), String::new()),
        };
        let tooltip_title = subject.clone();
        let tooltip_meta = if byline.is_empty() {
            sha.display_short()
        } else {
            format!("{byline} • {}", sha.display_short())
        };
        let colors = cx.theme().colors();

        let row = h_flex()
            .id(("file-history-section-row", index))
            .h(ROW_HEIGHT)
            .w_full()
            .pl_1p5()
            .pr_1()
            .gap_1p5()
            .cursor_pointer()
            .rounded_md()
            .when(self.selected == Some(sha), |this| {
                this.bg(colors.ghost_element_selected)
            })
            .hover(|style| style.bg(colors.ghost_element_hover))
            .child(div().flex_none().child(avatar))
            .child(div().flex_1().min_w_0().child(linked_subject(
                ("file-history-section-issue", index),
                subject,
                LabelSize::Small,
                false,
                cx,
            )))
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
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.open_revision(index, event.click_count() > 1, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.deploy_context_menu(sha, event.position, window, cx);
                }),
            );

        div().w_full().px_1().child(row).into_any_element()
    }

    fn placeholder(&self) -> Option<SharedString> {
        if self.file.is_none() {
            return Some("Open a file to see its commits".into());
        }
        if !self.revisions.is_empty() {
            return None;
        }
        Some(match &self.history {
            History::Outdated | History::Loading => "Loading commits…".into(),
            History::Loaded => "No commits have changed this file yet".into(),
            History::Failed(error) => format!("Failed to load commits: {error}").into(),
        })
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(message) = self.placeholder() {
            return h_flex()
                .size_full()
                .px_2()
                .justify_center()
                .child(
                    Label::new(message)
                        .size(LabelSize::Small)
                        .color(Color::Placeholder),
                )
                .into_any_element();
        }
        div()
            .size_full()
            .child(
                uniform_list(
                    "file-history-section-rows",
                    self.revisions.len(),
                    cx.processor(Self::render_rows),
                )
                .size_full()
                .track_scroll(&self.scroll_handle),
            )
            .vertical_scrollbar_for(&self.scroll_handle, window, cx)
            .into_any_element()
    }

    fn resize(&mut self, event: &DragMoveEvent<DraggedFileHistorySectionEdge>, window: &Window) {
        let height = event.bounds.bottom() - event.event.position.y;
        let max_height = (window.viewport_size().height * self.max_window_fraction).max(MIN_HEIGHT);
        self.state.height = height.clamp(MIN_HEIGHT, max_height).into();
    }
}

impl Focusable for FileHistorySection {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for FileHistorySection {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let expanded = self.state.expanded;

        v_flex()
            .id("git-panel-file-history-section")
            .relative()
            .flex_none()
            .w_full()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .track_focus(&self.focus_handle)
            .when(expanded, |this| {
                this.h(px(self.state.height))
                    .max_h(window.viewport_size().height * self.max_window_fraction)
                    .on_drag_move::<DraggedFileHistorySectionEdge>(cx.listener(
                        |this, event, window, cx| {
                            this.resize(event, window);
                            cx.emit(FileHistorySectionEvent::StateChanged);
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
                        .id("file-history-section-resize-handle")
                        .absolute()
                        .top(px(-3.0))
                        .left_0()
                        .w_full()
                        .h(px(6.0))
                        .cursor_row_resize()
                        .on_drag(DraggedFileHistorySectionEdge, |_, _, _, cx| {
                            cx.new(|_| Empty)
                        }),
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
    use gpui::TestAppContext;
    use project::{FakeFs, Project};
    use settings::SettingsStore;
    use std::path::Path;
    use workspace::{MultiWorkspace, OpenOptions};

    #[gpui::test]
    async fn test_section_follows_the_active_file(cx: &mut TestAppContext) {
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
            serde_json::json!({ ".git": {}, "a.txt": "a", "b.txt": "b" }),
        )
        .await;
        let project = Project::test(fs, [Path::new("/project")], cx).await;
        cx.run_until_parked();
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let section = cx
            .new(|cx| FileHistorySection::new(FileHistorySectionState::default(), &workspace, cx));
        cx.run_until_parked();
        section.read_with(cx, |section, _| {
            assert_eq!(
                section.placeholder().as_deref(),
                Some("Open a file to see its commits")
            );
        });

        for name in ["a.txt", "b.txt"] {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.open_abs_path(
                        Path::new("/project").join(name),
                        OpenOptions::default(),
                        window,
                        cx,
                    )
                })
                .await
                .expect("file should open");
            cx.executor().advance_clock(LOAD_DELAY);
            cx.run_until_parked();
            section.read_with(cx, |section, _| {
                let file = section.file.as_ref().expect("file should be followed");
                assert_eq!(file.path.as_unix_str(), name);
                assert_eq!(
                    section.placeholder().as_deref(),
                    Some("No commits have changed this file yet")
                );
            });
        }

        // An item without a file, such as an opened commit, keeps the list.
        workspace.update_in(cx, |workspace, window, cx| {
            let item = cx.new(workspace::item::test::TestItem::new);
            workspace.add_item_to_active_pane(Box::new(item), None, true, window, cx);
        });
        cx.run_until_parked();
        section.read_with(cx, |section, _| {
            let file = section.file.as_ref().expect("file should be kept");
            assert_eq!(file.path.as_unix_str(), "b.txt");
        });
    }
}
