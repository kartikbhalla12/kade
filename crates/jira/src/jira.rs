mod attachment_media;
mod client;
mod criteria;
mod document;
mod full_screen;
mod issue_media;
mod issue_sidebar;
mod issue_view;
mod jira_panel;
mod media_tab;
mod status_groups;
mod store;

pub use issue_view::IssueView;
pub use jira_panel::JiraPanel;

use gpui::App;
use workspace::Workspace;

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        jira_panel::register(workspace);
    })
    .detach();
}
