use std::time::Duration;

use claude_completion::{ChatMatch, EnvironmentTask, MIN_SEARCH_CHARACTERS, search_chats};
use collections::{HashMap, HashSet};
use gpui::{AnyElement, App, Context, HighlightStyle, SharedString, StyledText, Task};
use ui::prelude::*;

use crate::{ListEntry, Sidebar};

const DEBOUNCE: Duration = Duration::from_millis(250);

/// Finds chats by what was written in them. Titles are searched right away, by the list itself.
#[derive(Default)]
pub(crate) struct MessageSearch {
    query: String,
    matches: HashMap<String, ChatMatch>,
    /// Set while a search runs.
    task: Option<Task<()>>,
}

impl MessageSearch {
    pub(crate) fn get(&self, session_id: &str, query: &str) -> Option<&ChatMatch> {
        // The matches of a shorter text would be wrong until the new ones are there.
        self.matches
            .get(session_id)
            .filter(|_| self.query == query.trim())
    }

    pub(crate) fn is_searching(&self) -> bool {
        self.task.is_some()
    }
}

impl Sidebar {
    pub(crate) fn search_messages(&mut self, query: &str, cx: &mut Context<Self>) {
        let query = query.trim().to_string();
        if query == self.message_search.query {
            return;
        }
        self.message_search = MessageSearch {
            query: query.clone(),
            ..Default::default()
        };
        if query.chars().count() < MIN_SEARCH_CHARACTERS {
            return;
        }
        self.message_search.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            // By now the list has loaded the chats of closed projects too.
            let Ok(search) = this.update(cx, |this, cx| {
                let sessions = this
                    .contents
                    .searchable_sessions
                    .iter()
                    .cloned()
                    .collect::<HashSet<_>>();
                let environments = this.project_environments(cx);
                search_chats(sessions, query, environments, cx)
            }) else {
                return;
            };
            let matches = search.await;
            this.update(cx, |this, cx| {
                this.show_message_matches(matches, cx);
            })
            .ok();
        }));
        cx.notify();
    }

    fn project_environments(&self, cx: &mut Context<Self>) -> Vec<EnvironmentTask> {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return Vec::new();
        };
        let projects = multi_workspace
            .read(cx)
            .workspaces()
            .map(|workspace| workspace.read(cx).project().clone())
            .filter(|project| project.read(cx).is_local())
            .collect::<Vec<_>>();
        projects
            .into_iter()
            .map(|project| {
                let environment = project.read(cx).environment().clone();
                environment.update(cx, |environment, cx| environment.default_environment(cx))
            })
            .collect()
    }

    pub(crate) fn show_message_matches(
        &mut self,
        matches: HashMap<String, ChatMatch>,
        cx: &mut Context<Self>,
    ) {
        let thread_at = |this: &Self, index: usize| match this.contents.entries.get(index) {
            Some(ListEntry::Thread(thread)) => Some(thread.metadata.thread_id),
            _ => None,
        };
        let selected = self.selection.and_then(|index| thread_at(self, index));
        self.message_search.matches = matches;
        self.message_search.task = None;
        self.update_entries(cx);
        // The new rows move the others, and Enter must still open the chat that was selected.
        if selected.is_some() {
            self.selection = (0..self.contents.entries.len())
                .find(|index| thread_at(self, *index) == selected)
                .or(self.selection);
        }
        cx.notify();
    }

    /// Opens the chat with the find bar at what was found.
    pub(crate) fn find_match_when_open(
        &self,
        thread_id: agent_ui::ThreadId,
        cx: &mut Context<Self>,
    ) {
        agent_ui::find_when_open(thread_id, self.message_search.query.clone(), cx);
    }

    /// Says what the search still does or has found, below the list.
    pub(crate) fn render_search_summary(&self) -> Option<AnyElement> {
        let search = &self.message_search;
        let text: SharedString = if search.is_searching() {
            "Searching in messages…".into()
        } else if search.matches.is_empty() {
            return None;
        } else {
            let messages = search
                .matches
                .values()
                .map(|found| found.message_count)
                .sum::<usize>();
            let count = |count: usize, name: &str| match count {
                1 => format!("1 {name}"),
                count => format!("{count} {name}s"),
            };
            format!(
                "Found in {} of {}",
                count(messages, "message"),
                count(search.matches.len(), "chat"),
            )
            .into()
        };
        Some(
            h_flex()
                .debug_selector(|| "search-summary".into())
                .flex_none()
                .px_3()
                .py_1()
                .child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
                .into_any_element(),
        )
    }
}

pub(crate) fn render_match(found: &ChatMatch, cx: &App) -> AnyElement {
    let author = if found.is_from_user {
        "You: "
    } else {
        "Claude: "
    };
    let text = format!("{author}{}", found.excerpt);
    let range = author.len() + found.found.start..author.len() + found.found.end;
    let highlight = HighlightStyle {
        background_color: Some(cx.theme().colors().search_match_background),
        color: Some(cx.theme().colors().text),
        ..Default::default()
    };
    v_flex()
        .w_full()
        .min_w_0()
        .text_ui_sm(cx)
        .text_color(cx.theme().colors().text_muted)
        .child(
            div()
                .w_full()
                .line_clamp(2)
                .text_ellipsis()
                .child(StyledText::new(text).with_highlights([(range, highlight)])),
        )
        .when(found.message_count > 1, |this| {
            this.child(
                Label::new(format!("{} more in this chat", found.message_count - 1))
                    .size(LabelSize::Small)
                    .color(Color::Placeholder),
            )
        })
        .into_any_element()
}
