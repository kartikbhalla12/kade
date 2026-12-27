use super::*;
use gpui::Global;

/// Text to find in a chat, set before the chat is open.
struct SearchedText {
    thread_id: ThreadId,
    query: String,
}

impl Global for SearchedText {}

/// Shows the last place of this text in a chat, once that is open.
pub fn find_when_open(thread_id: ThreadId, query: String, cx: &mut App) {
    cx.set_global(SearchedText { thread_id, query });
}

impl ConversationView {
    /// Does nothing until the chat has loaded, which calls this again.
    pub(crate) fn find_searched_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_for_this_chat = cx
            .try_global::<SearchedText>()
            .is_some_and(|searched| searched.thread_id == self.thread_id);
        if !is_for_this_chat {
            return;
        }
        let Some(view) = self.root_thread_view() else {
            return;
        };
        let SearchedText { query, .. } = cx.remove_global::<SearchedText>();
        view.update(cx, |view, cx| view.find_last(&query, window, cx));
    }
}
