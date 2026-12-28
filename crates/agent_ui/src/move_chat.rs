//! Moves a chat to another worktree of its repository, which the user knows as a workspace.

use crate::{
    Agent, AgentPanel, ConversationView,
    conversation_view::Relocation,
    thread_metadata_store::{ThreadId, ThreadMetadata, ThreadMetadataStore},
};
use anyhow::{Context as _, Result};
use git::repository::Worktree as GitWorktree;
use git_ui_core::worktree_service;
use gpui::{App, AsyncApp, Entity, PromptLevel, SharedString, TaskExt as _};
use project::{Project, git_store::RepositorySnapshot};
use std::path::{Path, PathBuf};
use ui::{ContextMenu, IconPosition};
use util::ResultExt as _;
use workspace::Workspace;
use zed_actions::{CreateWorktree, NewWorktreeBranchTarget, SwitchWorktree};

#[derive(Clone, Debug, PartialEq)]
pub struct ChatDestination {
    pub path: PathBuf,
    pub name: SharedString,
}

#[derive(Clone)]
pub enum Target {
    Existing(ChatDestination),
    New,
}

/// A chat of several folders has no single worktree that could take its place.
pub(crate) fn can_move(metadata: &ThreadMetadata) -> bool {
    !metadata.archived
        && !metadata.is_draft()
        && metadata.remote_connection.is_none()
        && metadata.agent_id != *agent::ZED_AGENT_ID
        && metadata.folder_paths().paths().len() == 1
}

fn root_repository(project: &Project, cx: &App) -> Option<RepositorySnapshot> {
    let mut roots = project.visible_worktrees(cx);
    let root = roots.next()?;
    if roots.next().is_some() {
        return None;
    }
    let root = root.read(cx).abs_path();
    project.repositories(cx).values().find_map(|repository| {
        let snapshot = repository.read(cx).snapshot();
        (snapshot.work_directory_abs_path == root).then_some(snapshot)
    })
}

fn workspace_name(repository: &RepositorySnapshot, worktree: &GitWorktree) -> SharedString {
    if worktree.is_main {
        // Its folder is named like the project, which says nothing here.
        worktree
            .branch_name()
            .map_or_else(|| "main worktree".into(), |name| name.to_string().into())
    } else {
        worktree
            .directory_name(repository.main_worktree_abs_path(), repository.path_style)
            .into()
    }
}

/// The worktrees that a chat of this project can live in, starting with the one of the project.
pub(crate) fn destinations(project: &Project, cx: &App) -> Vec<ChatDestination> {
    let Some(repository) = root_repository(project, cx) else {
        return Vec::new();
    };
    let current = GitWorktree {
        path: repository.work_directory_abs_path.to_path_buf(),
        ref_name: repository
            .branch
            .as_ref()
            .map(|branch| branch.ref_name.clone()),
        sha: SharedString::default(),
        is_main: !repository.is_linked_worktree(),
        is_bare: false,
    };
    std::iter::once(&current)
        .chain(repository.linked_worktrees())
        .filter(|worktree| !worktree.is_bare)
        .map(|worktree| ChatDestination {
            path: worktree.path.clone(),
            name: workspace_name(&repository, worktree),
        })
        .collect()
}

/// Adds "Move to Workspace" if the chat can be moved. `base` is any open workspace of its project.
pub fn add_move_menu(
    menu: ContextMenu,
    thread_id: ThreadId,
    base: &Entity<Workspace>,
    cx: &App,
) -> ContextMenu {
    let current_path = ThreadMetadataStore::try_global(cx).and_then(|store| {
        let metadata = store.read(cx).entry(thread_id)?;
        can_move(metadata).then(|| metadata.folder_paths().paths().first().cloned())?
    });
    let Some(current_path) = current_path else {
        return menu;
    };
    let mut destinations = destinations(base.read(cx).project().read(cx), cx);
    if destinations.is_empty() {
        return menu;
    }
    destinations.sort_by_key(|destination| destination.path != current_path);

    let base = base.clone();
    menu.submenu("Move to Workspace", move |mut menu, _, _| {
        for destination in destinations.clone() {
            let base = base.clone();
            let is_current = destination.path == current_path;
            menu = menu.toggleable_entry(
                destination.name.clone(),
                is_current,
                IconPosition::End,
                None,
                move |_, cx| {
                    if !is_current {
                        let target = Target::Existing(destination.clone());
                        move_chat(thread_id, base.clone(), target, cx);
                    }
                },
            );
        }
        let base = base.clone();
        menu.separator().entry("New Workspace", None, move |_, cx| {
            move_chat(thread_id, base.clone(), Target::New, cx);
        })
    })
}

/// Moves the chat and shows it in its new workspace. `base` is any open workspace of its project.
pub fn move_chat(thread_id: ThreadId, base: Entity<Workspace>, target: Target, cx: &mut App) {
    cx.spawn(async move |cx| {
        let result = move_chat_inner(thread_id, &base, target, cx).await;
        if let Err(error) = &result {
            base.update(cx, |workspace, cx| {
                workspace.show_error(format!("Could not move the chat: {error:#}"), cx);
            });
        }
        result
    })
    .detach_and_log_err(cx);
}

fn find_open_chat(
    thread_id: ThreadId,
    base: &Entity<Workspace>,
    cx: &App,
) -> Option<(Entity<AgentPanel>, Entity<ConversationView>)> {
    let multi_workspace = base.read(cx).multi_workspace()?.upgrade()?;
    multi_workspace.read(cx).workspaces().find_map(|workspace| {
        let panel = workspace.read(cx).panel::<AgentPanel>(cx)?;
        let view = panel
            .read(cx)
            .conversation_view_for_id(&thread_id, cx)?
            .clone();
        Some((panel, view))
    })
}

/// The name of the workspace at `path`, for the note in the moved chat.
fn name_of(path: &Path, base: &Entity<Workspace>, cx: &App) -> SharedString {
    destinations(base.read(cx).project().read(cx), cx)
        .into_iter()
        .find(|destination| destination.path == path)
        .map(|destination| destination.name)
        .unwrap_or_else(|| {
            path.file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned()
                .into()
        })
}

async fn move_chat_inner(
    thread_id: ThreadId,
    base: &Entity<Workspace>,
    target: Target,
    cx: &mut AsyncApp,
) -> Result<()> {
    let (from, agent) = cx.update(|cx| {
        let store = ThreadMetadataStore::global(cx);
        let metadata = store
            .read(cx)
            .entry(thread_id)
            .filter(|metadata| can_move(metadata))
            .context("This chat can't be moved")?;
        let path = metadata
            .folder_paths()
            .paths()
            .first()
            .context("The chat has no folder")?;
        anyhow::Ok((
            name_of(path, base, cx),
            Agent::from(metadata.agent_id.clone()),
        ))
    })?;

    let stops_background_work = match cx.update(|cx| find_open_chat(thread_id, base, cx)) {
        Some((panel, view)) if view.read_with(cx, |view, cx| view.has_background_work(cx)) => {
            let window = panel.read_with(cx, |panel, _| panel.host_window());
            let answer = window.update(cx, |_, window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    "Move this chat?",
                    Some(
                        "A command is still running in the background. It stops when the chat \
                         moves, because the agent restarts in the new folder.",
                    ),
                    &["Move Chat", "Cancel"],
                    cx,
                )
            })?;
            if answer.await != Ok(0) {
                return Ok(());
            }
            true
        }
        _ => false,
    };

    // Opening a workspace already shows the user what went wrong.
    let Some(workspace) = open_target(base, target, cx).await.log_err() else {
        return Ok(());
    };
    let new_panel = workspace
        .read_with(cx, |workspace, cx| workspace.panel::<AgentPanel>(cx))
        .context("The workspace has no chat panel")?;

    // Looked up again, because the chat may have been closed or opened in the meantime.
    let moved = match cx.update(|cx| find_open_chat(thread_id, base, cx)) {
        Some((panel, _)) if panel != new_panel => {
            let window = panel.read_with(cx, |panel, _| panel.host_window());
            window.update(cx, |_, window, cx| {
                panel.update(cx, |panel, cx| panel.take_chat(thread_id, window, cx))
            })?
        }
        _ => None,
    };
    cx.update(|cx| {
        let worktree_paths = workspace.read(cx).project().read(cx).worktree_paths(cx);
        ThreadMetadataStore::global(cx).update(cx, |store, cx| {
            store.update_worktree_paths(&[thread_id], worktree_paths, cx);
        });
    });

    let relocation = Relocation::new(from, stops_background_work);
    let window = new_panel.read_with(cx, |panel, _| panel.host_window());
    window.update(cx, |_, window, cx| {
        new_panel.update(cx, |panel, cx| {
            panel.place_chat(thread_id, agent, moved, relocation, window, cx);
        });
    })?;
    let window = workspace.read_with(cx, |workspace, _| workspace.own_window());
    window.update(cx, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.focus_panel::<AgentPanel>(window, cx);
        });
    })
}

async fn open_target(
    base: &Entity<Workspace>,
    target: Target,
    cx: &mut AsyncApp,
) -> Result<Entity<Workspace>> {
    // The chats can be in a window of their own, but workspaces only open in the code window.
    let window = base.read_with(cx, |workspace, _| workspace.own_window());
    match target {
        Target::Existing(destination) => {
            let action = SwitchWorktree {
                path: destination.path,
                display_name: destination.name.to_string(),
            };
            window
                .update(cx, |_, window, cx| {
                    base.update(cx, |workspace, cx| {
                        worktree_service::switch_to_worktree(workspace, &action, window, None, cx)
                    })
                })?
                .await
        }
        Target::New => {
            let action = CreateWorktree {
                worktree_name: None,
                branch_target: NewWorktreeBranchTarget::CurrentBranch,
            };
            let created = window
                .update(cx, |_, window, cx| {
                    base.update(cx, |workspace, cx| {
                        worktree_service::create_worktree_workspace(
                            workspace, &action, window, None, cx,
                        )
                    })
                })?
                .await?;
            let multi_workspace = base
                .read_with(cx, |workspace, _| workspace.multi_workspace().cloned())
                .and_then(|multi_workspace| multi_workspace.upgrade())
                .context("The window was closed")?;
            window.update(cx, |_, window, cx| {
                multi_workspace.update(cx, |multi_workspace, cx| {
                    multi_workspace.activate(created.workspace.clone(), None, window, cx);
                });
            })?;
            Ok(created.workspace)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        active_session_id, active_thread_id, init_test, open_thread_with_custom_connection,
        send_message, type_draft_prompt,
    };
    use acp_thread::{AcpThread, StubAgentConnection, ThreadStatus};
    use agent_client_protocol::{v1::schema as acp, v2::schema as acp_v2};
    use fs::FakeFs;
    use gpui::{AppContext as _, TestAppContext, VisualTestContext};
    use serde_json::json;
    use std::sync::Arc;
    use workspace::MultiWorkspace;

    const NEW_PATH: &str = "/gift-cards";

    struct Setup {
        fs: Arc<FakeFs>,
        workspace: Entity<Workspace>,
        panel: Entity<AgentPanel>,
        multi_workspace: Entity<MultiWorkspace>,
        connection: StubAgentConnection,
    }

    fn add_panel(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<AgentPanel> {
        workspace.update_in(cx, |workspace, window, cx| {
            let panel = cx.new(|cx| AgentPanel::new(workspace, window, cx));
            workspace.add_panel(panel.clone(), window, cx);
            panel
        })
    }

    async fn setup(cx: &mut TestAppContext) -> (Setup, VisualTestContext) {
        init_test(cx);
        cx.update(|cx| {
            ::agent::ThreadStore::init_global(cx);
            ThreadMetadataStore::init_global(cx);
            language_model::LanguageModelRegistry::test(cx);
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/bookshop", json!({ ".git": {}, "src": {} }))
            .await;
        fs.set_branch_name(Path::new("/bookshop/.git"), Some("main"));
        cx.update(|cx| <dyn fs::Fs>::set_global(fs.clone(), cx));
        let project = Project::test(fs.clone(), [Path::new("/bookshop")], cx).await;
        project
            .update(cx, |project, cx| project.git_scans_complete(cx))
            .await;
        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let multi_workspace = window.root(cx).expect("the window should be open");
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let panel = add_panel(&workspace, &mut cx);
        cx.run_until_parked();

        let connection = StubAgentConnection::new()
            .with_supports_load_session(true)
            .with_supports_close_session(true);
        open_thread_with_custom_connection(&panel, connection.clone(), &mut cx);
        send_message(&panel, &mut cx);
        let setup = Setup {
            fs,
            workspace,
            panel,
            multi_workspace,
            connection,
        };
        (setup, cx)
    }

    impl Setup {
        async fn make_worktree(&self, cx: &mut VisualTestContext) {
            self.fs
                .add_linked_worktree_for_repo(
                    Path::new("/bookshop/.git"),
                    true,
                    GitWorktree {
                        path: PathBuf::from(NEW_PATH),
                        ref_name: Some("refs/heads/gifts".into()),
                        sha: "aaa".into(),
                        is_main: false,
                        is_bare: false,
                    },
                )
                .await;
            cx.run_until_parked();
        }

        /// The panels of a real workspace are added by the app, which doesn't run here.
        async fn open_new_workspace(&self, cx: &mut VisualTestContext) -> Entity<AgentPanel> {
            let project = Project::test(self.fs.clone(), [Path::new(NEW_PATH)], cx).await;
            project
                .update(cx, |project, cx| project.git_scans_complete(cx))
                .await;
            let workspace = self
                .multi_workspace
                .update_in(cx, |multi_workspace, window, cx| {
                    let shown = multi_workspace.workspace().clone();
                    let added = multi_workspace.test_add_workspace(project, window, cx);
                    multi_workspace.activate(shown, None, window, cx);
                    added
                });
            let panel = add_panel(&workspace, cx);
            cx.run_until_parked();
            panel
        }

        fn thread(&self, cx: &VisualTestContext) -> Entity<AcpThread> {
            self.panel.read_with(cx, |panel, cx| {
                panel.active_agent_thread(cx).expect("an open chat")
            })
        }

        fn finish_step(&self, step: serde_json::Value, cx: &mut VisualTestContext) {
            let update: acp_v2::ToolCallUpdate =
                serde_json::from_value(step).expect("the step should deserialize");
            self.thread(cx)
                .update(cx, |thread, cx| thread.upsert_wire_tool_call(update, cx))
                .expect("the step should apply");
            cx.run_until_parked();
        }

        fn move_to_new_workspace(&self, thread_id: ThreadId, cx: &mut VisualTestContext) {
            let target = Target::Existing(ChatDestination {
                path: PathBuf::from(NEW_PATH),
                name: "gift-cards".into(),
            });
            cx.update(|_, cx| move_chat(thread_id, self.workspace.clone(), target, cx));
            cx.run_until_parked();
        }
    }

    fn worktree_step(id: &str) -> serde_json::Value {
        json!({
            "toolCallId": id, "title": "Terminal", "kind": "execute", "status": "completed",
            "rawInput": {"command": "git worktree add ../gift-cards -b gifts"},
        })
    }

    fn chat_folder(thread_id: ThreadId, cx: &mut VisualTestContext) -> Vec<PathBuf> {
        cx.update(|_, cx| {
            ThreadMetadataStore::global(cx)
                .read(cx)
                .entry(thread_id)
                .expect("the chat should be saved")
                .folder_paths()
                .paths()
                .to_vec()
        })
    }

    #[gpui::test]
    async fn test_offers_to_move_when_the_agent_makes_a_workspace(cx: &mut TestAppContext) {
        let (setup, mut cx) = setup(cx).await;
        let cx = &mut cx;
        let offer = |cx: &mut VisualTestContext| {
            setup.panel.read_with(cx, |panel, cx| {
                let view = panel.active_thread_view(cx).expect("a view of the chat");
                view.read(cx)
                    .move_offer()
                    .map(|destination| destination.name.clone())
            })
        };

        setup.make_worktree(cx).await;
        assert_eq!(offer(cx), None, "the user can have made it");
        setup.finish_step(worktree_step("make"), cx);
        assert_eq!(offer(cx), Some("gift-cards".into()));

        setup.connection.end_turn(
            active_session_id(&setup.panel, cx),
            acp::StopReason::EndTurn,
        );
        cx.run_until_parked();
        assert_eq!(
            offer(cx),
            Some("gift-cards".into()),
            "it stays until the user decides"
        );
    }

    #[gpui::test]
    async fn test_running_chat_moves_to_another_workspace(cx: &mut TestAppContext) {
        let (setup, mut cx) = setup(cx).await;
        let cx = &mut cx;
        setup.make_worktree(cx).await;
        let new_panel = setup.open_new_workspace(cx).await;
        type_draft_prompt(&setup.panel, "And then this", cx);
        let thread = setup.thread(cx);
        let thread_id = active_thread_id(&setup.panel, cx);
        let session_id = active_session_id(&setup.panel, cx);

        setup.move_to_new_workspace(thread_id, cx);

        setup.panel.read_with(cx, |panel, cx| {
            assert!(panel.conversation_view_for_id(&thread_id, cx).is_none());
        });
        new_panel.read_with(cx, |panel, cx| {
            assert_eq!(panel.active_thread_id(cx), Some(thread_id));
            assert_eq!(panel.active_agent_thread(cx).as_ref(), Some(&thread));
            assert_eq!(thread.read(cx).status(), ThreadStatus::Generating);
            let view = panel.active_thread_view(cx).expect("a view of the chat");
            assert_eq!(view.read(cx).moved_from(), Some(&"main".into()));
        });
        setup.multi_workspace.read_with(cx, |multi_workspace, cx| {
            let shown = multi_workspace.workspace().read(cx);
            assert_eq!(shown.panel::<AgentPanel>(cx).as_ref(), Some(&new_panel));
        });
        assert!(
            setup.connection.take_close_session_calls().is_empty(),
            "closing the session would stop the agent"
        );

        // A step saves the chat again, which must not bring it back to its old workspace.
        let update = serde_json::from_value(worktree_step("later")).expect("a valid step");
        thread
            .update(cx, |thread, cx| thread.upsert_wire_tool_call(update, cx))
            .expect("the step should apply");
        cx.run_until_parked();
        assert_eq!(chat_folder(thread_id, cx), [PathBuf::from(NEW_PATH)]);

        let old_thread = thread.downgrade();
        drop(thread);
        setup
            .connection
            .end_turn(session_id.clone(), acp::StopReason::EndTurn);
        cx.run_until_parked();

        assert!(old_thread.upgrade().is_none(), "nothing keeps it open");
        assert_eq!(
            setup.connection.take_close_session_calls(),
            std::slice::from_ref(&session_id)
        );
        new_panel.read_with(cx, |panel, cx| {
            assert_eq!(panel.active_thread_id(cx), Some(thread_id));
            let thread = panel.active_agent_thread(cx).expect("the chat is open");
            let thread = thread.read(cx);
            assert_eq!(thread.session_id(), &session_id);
            assert_eq!(
                thread.work_dirs().expect("a folder").paths(),
                [PathBuf::from(NEW_PATH)]
            );
            assert_eq!(
                thread.project().read(cx).default_path_list(cx).paths(),
                [PathBuf::from(NEW_PATH)]
            );
            let view = panel.active_thread_view(cx).expect("a view of the chat");
            let view = view.read(cx);
            assert_eq!(view.message_editor.read(cx).text(cx), "And then this");
            assert_eq!(view.moved_from(), Some(&"main".into()));
        });
        assert_eq!(chat_folder(thread_id, cx), [PathBuf::from(NEW_PATH)]);
    }

    #[gpui::test]
    async fn test_asks_before_moving_stops_a_background_command(cx: &mut TestAppContext) {
        let (setup, mut cx) = setup(cx).await;
        let cx = &mut cx;
        setup.make_worktree(cx).await;
        let new_panel = setup.open_new_workspace(cx).await;
        setup.finish_step(
            json!({
                "toolCallId": "serve", "title": "npm run dev", "kind": "execute",
                "status": "completed",
                "content": [{"type": "terminal", "terminalId": "server"}]
            }),
            cx,
        );
        let thread_id = active_thread_id(&setup.panel, cx);

        setup.move_to_new_workspace(thread_id, cx);
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(active_thread_id(&setup.panel, cx), thread_id);
        assert_eq!(chat_folder(thread_id, cx), [PathBuf::from("/bookshop")]);

        setup.move_to_new_workspace(thread_id, cx);
        cx.simulate_prompt_answer("Move Chat");
        cx.run_until_parked();
        assert_eq!(active_thread_id(&new_panel, cx), thread_id);
    }

    #[gpui::test]
    async fn test_background_command_that_starts_later_is_not_stopped(cx: &mut TestAppContext) {
        let (setup, mut cx) = setup(cx).await;
        let cx = &mut cx;
        setup.make_worktree(cx).await;
        let new_panel = setup.open_new_workspace(cx).await;
        let thread = setup.thread(cx);
        let thread_id = active_thread_id(&setup.panel, cx);
        let session_id = active_session_id(&setup.panel, cx);
        setup.move_to_new_workspace(thread_id, cx);

        let update = serde_json::from_value(json!({
            "toolCallId": "serve", "title": "npm run dev", "kind": "execute",
            "status": "completed",
            "content": [{"type": "terminal", "terminalId": "server"}]
        }))
        .expect("a valid step");
        thread
            .update(cx, |thread, cx| thread.upsert_wire_tool_call(update, cx))
            .expect("the step should apply");
        setup
            .connection
            .end_turn(session_id, acp::StopReason::EndTurn);
        cx.run_until_parked();

        new_panel.read_with(cx, |panel, cx| {
            assert_eq!(panel.active_agent_thread(cx).as_ref(), Some(&thread));
        });
        assert!(setup.connection.take_close_session_calls().is_empty());
    }

    #[gpui::test]
    async fn test_chat_that_is_not_open_moves(cx: &mut TestAppContext) {
        let (setup, mut cx) = setup(cx).await;
        let cx = &mut cx;
        setup.make_worktree(cx).await;
        let new_panel = setup.open_new_workspace(cx).await;
        let thread_id = active_thread_id(&setup.panel, cx);
        setup.connection.end_turn(
            active_session_id(&setup.panel, cx),
            acp::StopReason::EndTurn,
        );
        cx.run_until_parked();
        setup.panel.update_in(cx, |panel, window, cx| {
            panel.take_chat(thread_id, window, cx);
        });

        setup.move_to_new_workspace(thread_id, cx);
        assert_eq!(chat_folder(thread_id, cx), [PathBuf::from(NEW_PATH)]);
        assert_eq!(active_thread_id(&new_panel, cx), thread_id);
    }
}
