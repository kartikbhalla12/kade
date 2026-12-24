pub mod comment_ui;
mod github;
mod pull_request_files;
mod pull_request_view;
mod pull_requests_panel;
mod store;

pub use pull_request_view::PullRequestView;
pub use pull_requests_panel::PullRequestsPanel;

use gpui::App;
use workspace::Workspace;

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        pull_requests_panel::register(workspace);
    })
    .detach();
}
