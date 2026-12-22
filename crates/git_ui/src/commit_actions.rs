//! Actions that change the repository at a commit, such as cherry-picking it.

use editor::Editor;
use git::{
    Oid,
    repository::{CommitAction, CommitActionOutcome, InProgressOperation, ResetImpact},
};
use git_ui_core::notifications::show_error_toast;
use gpui::{
    App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, PromptLevel, SharedString,
    WeakEntity, Window,
};
use menu::{Cancel, Confirm};
use notifications::status_toast::StatusToast;
use project::git_store::Repository;
use ui::{ContextMenu, ContextMenuEntry, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

/// Adds the actions for `sha` to a commit's context menu.
pub(crate) fn add_commit_actions(
    menu: ContextMenu,
    sha: Oid,
    repository: Option<WeakEntity<Repository>>,
    workspace: WeakEntity<Workspace>,
    cx: &App,
) -> ContextMenu {
    let Some(repository) = repository.and_then(|repository| repository.upgrade()) else {
        return menu;
    };
    let snapshot = repository.read(cx);
    // Git refuses to start another operation before the current one is finished.
    let is_busy = snapshot.merge.operation.is_some();
    let sha_text = sha.to_string();
    let branches_here = snapshot
        .branch_list
        .iter()
        .filter(|branch| {
            !branch.is_remote()
                && !branch.is_head
                && branch
                    .most_recent_commit
                    .as_ref()
                    .is_some_and(|commit| commit.sha == sha_text)
        })
        .map(|branch| SharedString::from(branch.name().to_string()))
        .collect::<Vec<_>>();
    let current_branch = snapshot
        .branch
        .as_ref()
        .map(|branch| branch.name().to_string());

    let entry = {
        let repository = repository.clone();
        let workspace = workspace.clone();
        move |label: &'static str, action: CommitAction| {
            let repository = repository.clone();
            let workspace = workspace.clone();
            ContextMenuEntry::new(label)
                .disabled(is_busy)
                .handler(move |window, cx| {
                    run_commit_action(
                        action,
                        sha,
                        repository.clone(),
                        workspace.clone(),
                        window,
                        cx,
                    );
                })
        }
    };

    let mut menu = menu.separator();
    for branch in branches_here {
        let repository = repository.clone();
        let workspace = workspace.clone();
        menu = menu.item(
            ContextMenuEntry::new(format!("Checkout {branch}"))
                .disabled(is_busy)
                .handler(move |_, cx| {
                    checkout_branch(branch.clone(), repository.clone(), workspace.clone(), cx);
                }),
        );
    }
    let reset_target = current_branch.unwrap_or_else(|| "HEAD".to_string());
    menu.item(entry("Checkout Commit", CommitAction::Checkout))
        .item({
            let repository = repository.clone();
            ContextMenuEntry::new("Create Branch from Here…")
                .disabled(is_busy)
                .handler(move |window, cx| {
                    let repository = repository.clone();
                    workspace
                        .update(cx, |workspace, cx| {
                            let handle = cx.weak_entity();
                            workspace.toggle_modal(window, cx, |window, cx| {
                                CreateBranchModal::new(sha, repository, handle, window, cx)
                            });
                        })
                        .log_err();
                })
        })
        .item(entry("Cherry-Pick", CommitAction::CherryPick))
        .item(entry("Revert", CommitAction::Revert))
        .submenu(
            format!("Reset {reset_target} to Here"),
            move |menu, _, _| {
                menu.item(entry("Keep Changes…", CommitAction::ResetKeepingChanges))
                    .item(entry(
                        "Discard Changes…",
                        CommitAction::ResetDiscardingChanges,
                    ))
            },
        )
        .separator()
}

fn checkout_branch(
    branch: SharedString,
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    cx: &mut App,
) {
    let checkout = repository.update(cx, |repository, _| {
        repository.change_branch(branch.to_string())
    });
    cx.spawn(async move |cx| {
        let result = checkout.await.map_err(Into::into).flatten();
        cx.update(|cx| match result {
            Ok(()) => show_success(format!("Switched to {branch}"), &workspace, cx),
            Err(error) => show_failure("checkout", error, &workspace, cx),
        });
    })
    .detach();
}

pub(crate) fn run_commit_action(
    action: CommitAction,
    sha: Oid,
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let previous_head = repository
        .read(cx)
        .head_commit
        .as_ref()
        .and_then(|commit| commit.sha.parse::<Oid>().ok());
    let is_reset = matches!(
        action,
        CommitAction::ResetKeepingChanges | CommitAction::ResetDiscardingChanges
    );
    let impact = is_reset
        .then(|| repository.update(cx, |repository, _| repository.reset_impact(sha.to_string())));

    window
        .spawn(cx, async move |cx| {
            if let Some(impact) = impact {
                let impact = match impact.await.map_err(Into::into).flatten() {
                    Ok(impact) => impact,
                    Err(error) => {
                        cx.update(|_, cx| show_failure("reset", error, &workspace, cx))
                            .ok();
                        return;
                    }
                };
                let (message, detail, confirm) = describe_reset(action, sha, &impact);
                let Ok(answer) = cx.update(|window, cx| {
                    window.prompt(
                        PromptLevel::Warning,
                        &message,
                        Some(&detail),
                        &[confirm, "Cancel"],
                        cx,
                    )
                }) else {
                    return;
                };
                if answer.await != Ok(0) {
                    return;
                }
            }

            let outcome = repository
                .update(cx, |repository, cx| {
                    repository.run_commit_action(action, sha.to_string(), cx)
                })
                .await
                .map_err(Into::into)
                .flatten();
            cx.update(|_, cx| match outcome {
                Ok(CommitActionOutcome::Done) => {
                    let mut message = success_message(action, sha);
                    if is_reset && let Some(previous_head) = previous_head {
                        // This is all that is needed to go back.
                        message.push_str(&format!(" (was {})", previous_head.display_short()));
                    }
                    show_success(message, &workspace, cx);
                }
                Ok(CommitActionOutcome::Conflicts) => {
                    show_success(conflict_message(action), &workspace, cx)
                }
                Err(error) => show_failure(command_name(action), error, &workspace, cx),
            })
            .ok();
        })
        .detach();
}

fn describe_reset(
    action: CommitAction,
    sha: Oid,
    impact: &ResetImpact,
) -> (String, String, &'static str) {
    let discards = action == CommitAction::ResetDiscardingChanges;
    let commits = |count: usize| format!("{count} commit{}", if count == 1 { "" } else { "s" });
    let mut details = Vec::new();
    if impact.commits > 0 {
        details.push(if discards {
            format!(
                "{} and their changes will be removed from this branch.",
                commits(impact.commits)
            )
        } else {
            format!(
                "{} will be removed from this branch. Their changes stay in your files.",
                commits(impact.commits)
            )
        });
    }
    if impact.pushed_commits > 0 {
        details.push(format!(
            "{} already pushed, so pushing this branch will need force.",
            match impact.pushed_commits {
                1 => "1 of them was".to_string(),
                count => format!("{count} of them were"),
            }
        ));
    }
    if discards && impact.changed_files > 0 {
        details.push(format!(
            "Uncommitted changes in {} file{} will be lost for good.",
            impact.changed_files,
            if impact.changed_files == 1 { "" } else { "s" }
        ));
    }
    if discards && impact.overwritten_files > 0 {
        details.push(format!(
            "{} untracked file{} will be replaced by the version in that commit.",
            impact.overwritten_files,
            if impact.overwritten_files == 1 {
                ""
            } else {
                "s"
            }
        ));
    }
    let short_sha = sha.display_short();
    if discards {
        (
            format!("Reset to {short_sha} and discard changes?"),
            details.join("\n\n"),
            "Reset and Discard",
        )
    } else {
        (
            format!("Reset to {short_sha}?"),
            details.join("\n\n"),
            "Reset",
        )
    }
}

fn command_name(action: CommitAction) -> &'static str {
    match action {
        CommitAction::Checkout => "checkout",
        CommitAction::CherryPick => "cherry-pick",
        CommitAction::Revert => "revert",
        CommitAction::ResetKeepingChanges | CommitAction::ResetDiscardingChanges => "reset",
    }
}

fn success_message(action: CommitAction, sha: Oid) -> String {
    let sha = sha.display_short();
    match action {
        CommitAction::Checkout => format!("Checked out {sha}, without a branch"),
        CommitAction::CherryPick => format!("Cherry-picked {sha}"),
        CommitAction::Revert => format!("Reverted {sha}"),
        CommitAction::ResetKeepingChanges | CommitAction::ResetDiscardingChanges => {
            format!("Reset to {sha}")
        }
    }
}

fn conflict_message(action: CommitAction) -> String {
    format!(
        "The {} has conflicts. Resolve them, then continue in the Git panel",
        command_name(action)
    )
}

pub(crate) fn operation_name(operation: InProgressOperation) -> &'static str {
    match operation {
        InProgressOperation::Merge => "Merge",
        InProgressOperation::Rebase => "Rebase",
        InProgressOperation::CherryPick => "Cherry-pick",
        InProgressOperation::Revert => "Revert",
    }
}

/// Continues or aborts the operation that is waiting for conflicts to be
/// resolved. Aborting asks first, because it drops what was resolved so far.
pub(crate) fn finish_operation(
    operation: InProgressOperation,
    should_continue: bool,
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let name = operation_name(operation);
    let answer = (!should_continue).then(|| {
        window.prompt(
            PromptLevel::Warning,
            &format!("Abort the {}?", name.to_lowercase()),
            Some("Your branch goes back to how it was before. Conflicts you resolved are lost."),
            &[&format!("Abort {name}"), "Cancel"],
            cx,
        )
    });
    window
        .spawn(cx, async move |cx| {
            if let Some(answer) = answer
                && answer.await != Ok(0)
            {
                return;
            }
            let outcome = repository
                .update(cx, |repository, cx| {
                    repository.finish_operation(operation, should_continue, cx)
                })
                .await
                .map_err(Into::into)
                .flatten();
            cx.update(|_, cx| match outcome {
                Ok(CommitActionOutcome::Done) if should_continue => {
                    show_success(format!("{name} finished"), &workspace, cx)
                }
                Ok(CommitActionOutcome::Done) => {
                    show_success(format!("{name} aborted"), &workspace, cx)
                }
                Ok(CommitActionOutcome::Conflicts) => show_success(
                    format!("The next step of the {} has conflicts", name.to_lowercase()),
                    &workspace,
                    cx,
                ),
                Err(error) => show_failure(name.to_lowercase(), error, &workspace, cx),
            })
            .ok();
        })
        .detach();
}

fn show_success(message: String, workspace: &WeakEntity<Workspace>, cx: &mut App) {
    workspace
        .update(cx, |workspace, cx| {
            let toast = StatusToast::new(message, cx, |this, _| this);
            workspace.toggle_status_toast(toast, cx);
        })
        .log_err();
}

fn show_failure(
    action: impl Into<SharedString>,
    error: anyhow::Error,
    workspace: &WeakEntity<Workspace>,
    cx: &mut App,
) {
    if let Some(workspace) = workspace.upgrade() {
        show_error_toast(workspace, action, error, cx);
    }
}

struct CreateBranchModal {
    commit: Oid,
    editor: Entity<Editor>,
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
}

impl CreateBranchModal {
    fn new(
        commit: Oid,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Branch name", window, cx);
            editor
        });
        Self {
            commit,
            editor,
            repository,
            workspace,
        }
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Self>) {
        let name = git::normalize_branch_name(&self.editor.read(cx).text(cx));
        if name.is_empty() {
            return;
        }
        let workspace = self.workspace.clone();
        let commit = self.commit.to_string();
        let create = self.repository.update(cx, |repository, _| {
            repository.create_branch(name.clone(), Some(commit))
        });
        cx.spawn(async move |_, cx| {
            let result = create.await.map_err(Into::into).flatten();
            cx.update(|cx| match result {
                Ok(()) => show_success(format!("Created and switched to {name}"), &workspace, cx),
                Err(error) => show_failure("create branch", error, &workspace, cx),
            });
        })
        .detach();
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for CreateBranchModal {}
impl ModalView for CreateBranchModal {}
impl Focusable for CreateBranchModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for CreateBranchModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("CreateBranchModal")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .elevation_2(cx)
            .w(rems(34.))
            .child(
                h_flex()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .w_full()
                    .gap_1p5()
                    .child(Icon::new(IconName::GitBranchPlus).size(IconSize::XSmall))
                    .child(
                        Headline::new(format!(
                            "Create Branch from {}",
                            self.commit.display_short()
                        ))
                        .size(HeadlineSize::XSmall),
                    ),
            )
            .child(div().px_3().pb_3().w_full().child(self.editor.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_reset_prompt_describes_what_is_lost() {
        let sha: Oid = "1".repeat(40).parse().expect("valid sha");
        let impact = ResetImpact {
            commits: 3,
            pushed_commits: 1,
            changed_files: 2,
            overwritten_files: 1,
        };
        let (_, detail, _) = describe_reset(CommitAction::ResetKeepingChanges, sha, &impact);
        assert!(detail.contains("3 commits will be removed"));
        assert!(detail.contains("1 of them was already pushed"));
        assert!(!detail.contains("lost"));

        let (message, detail, confirm) =
            describe_reset(CommitAction::ResetDiscardingChanges, sha, &impact);
        assert!(message.contains("discard"));
        assert!(detail.contains("Uncommitted changes in 2 files will be lost for good"));
        assert!(detail.contains("1 untracked file will be replaced"));
        assert_eq!(confirm, "Reset and Discard");
    }
}
