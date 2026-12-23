use super::*;

/// Edits that change at most this many lines show them without being opened.
const SMALL_EDIT_LINES: u32 = 12;

/// Whether a tool call changed files. Over ACP v2, edits arrive as patches, which
/// [`ToolCall::diffs`] leaves out.
pub(super) fn is_edit(tool_call: &ToolCall) -> bool {
    matches!(tool_call.kind(), acp_v2::ToolKind::Edit)
        || tool_call.content().iter().any(|content| {
            matches!(
                content,
                ToolCallContent::Diff(_)
                    | ToolCallContent::LegacyDiff { .. }
                    | ToolCallContent::DiffPatch { .. }
            )
        })
}

/// `None` when the tool call has no changes that can be counted, such as a binary file's.
fn edit_stats(tool_call: &ToolCall, cx: &App) -> Option<DiffStats> {
    let mut total: Option<DiffStats> = None;
    for content in tool_call.content() {
        let stats = match content {
            ToolCallContent::Diff(diff) | ToolCallContent::LegacyDiff { diff, .. } => {
                diff.read(cx).line_stats(cx)
            }
            ToolCallContent::DiffPatch { source, .. } => {
                let Some(patch) = source
                    .patch
                    .as_ref()
                    .filter(|patch| patch.format == acp_v2::DiffPatchFormat::GitPatch)
                else {
                    continue;
                };
                patch_line_stats(&patch.text)
            }
            _ => continue,
        };
        let total = total.get_or_insert_default();
        total.lines_added += stats.lines_added;
        total.lines_removed += stats.lines_removed;
    }
    total
}

/// Counts by hunk header, because changed lines can themselves look like file headers.
fn patch_line_stats(patch: &str) -> DiffStats {
    let mut stats = DiffStats::default();
    let mut old_lines_left = 0;
    let mut new_lines_left = 0;
    for line in patch.lines() {
        if old_lines_left == 0 && new_lines_left == 0 {
            if let Some((old_count, new_count)) = hunk_line_counts(line) {
                old_lines_left = old_count;
                new_lines_left = new_count;
            }
            continue;
        }
        match line.as_bytes().first() {
            Some(b'+') => {
                stats.lines_added += 1;
                new_lines_left = new_lines_left.saturating_sub(1);
            }
            Some(b'-') => {
                stats.lines_removed += 1;
                old_lines_left = old_lines_left.saturating_sub(1);
            }
            Some(b'\\') => {}
            _ => {
                old_lines_left = old_lines_left.saturating_sub(1);
                new_lines_left = new_lines_left.saturating_sub(1);
            }
        }
    }
    stats
}

fn hunk_line_counts(line: &str) -> Option<(u32, u32)> {
    let (ranges, _) = line.strip_prefix("@@ -")?.split_once(" @@")?;
    let (old_range, new_range) = ranges.split_once(" +")?;
    let count = |range: &str| match range.split_once(',') {
        Some((_, count)) => count.parse().ok(),
        None => Some(1),
    };
    Some((count(old_range)?, count(new_range)?))
}

struct EditedFile {
    path: PathBuf,
    /// Set when the file wasn't simply changed.
    operation: Option<&'static str>,
}

fn edited_files(tool_call: &ToolCall, cx: &App) -> Vec<EditedFile> {
    let mut files: Vec<EditedFile> = Vec::new();
    for content in tool_call.content() {
        match content {
            ToolCallContent::Diff(diff) | ToolCallContent::LegacyDiff { diff, .. } => {
                files.extend(diff.read(cx).file_path(cx).map(|path| EditedFile {
                    path: path.into(),
                    operation: None,
                }));
            }
            ToolCallContent::DiffPatch { source, .. } => {
                files.extend(source.changes.iter().filter_map(|change| {
                    Some(EditedFile {
                        path: acp_thread::diff_change_path(change)?.to_path_buf(),
                        operation: match &change.operation {
                            acp_v2::DiffChangeOperation::Add(_) => Some("New"),
                            acp_v2::DiffChangeOperation::Delete(_) => Some("Deleted"),
                            acp_v2::DiffChangeOperation::Move(_) => Some("Moved"),
                            acp_v2::DiffChangeOperation::Copy(_) => Some("Copied"),
                            _ => None,
                        },
                    })
                }));
            }
            _ => {}
        }
    }
    files.dedup_by(|file, previous| file.path == previous.path);
    if files.is_empty() {
        files.extend(tool_call.locations.first().map(|location| EditedFile {
            path: location.path.clone(),
            operation: None,
        }));
    }
    files
}

impl ThreadView {
    /// Counts an edit's lines before it is first drawn, and opens it if it is small.
    pub(super) fn prepare_edit_card(
        &mut self,
        entry_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(AgentThreadEntry::ToolCall(tool_call)) =
            self.thread.read(cx).entries().get(entry_ix)
        else {
            return;
        };
        if tool_call.status() != ToolCallStatus::Completed
            || self.transcript.edit_stats.contains_key(&tool_call.id)
        {
            return;
        }
        let Some(stats) = edit_stats(tool_call, cx) else {
            return;
        };
        let tool_call_id = tool_call.id.clone();
        self.transcript
            .edit_stats
            .insert(tool_call_id.clone(), stats);

        let changed_lines = stats.lines_added + stats.lines_removed;
        if self.transcript.shows_every_entry
            || changed_lines == 0
            || !self.transcript.sized_edits.insert(tool_call_id.clone())
            || changed_lines > SMALL_EDIT_LINES
        {
            return;
        }
        self.entry_view_state.update(cx, |state, _cx| {
            state.expand_tool_call(tool_call_id);
        });
        self.materialize_tool_call_views(entry_ix, window, cx);
    }

    /// Edits that need the user's attention keep the full card, which has their controls.
    pub(super) fn has_compact_edit_card(tool_call: &ToolCall) -> bool {
        is_edit(tool_call)
            && !tool_call.can_cancel()
            && matches!(
                tool_call.status(),
                ToolCallStatus::Pending | ToolCallStatus::InProgress | ToolCallStatus::Completed
            )
    }

    pub(super) fn render_edit_card(
        &self,
        active_session_id: &acp_v2::SessionId,
        entry_ix: usize,
        tool_call: &ToolCall,
        focus_handle: &FocusHandle,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let is_open = self
            .entry_view_state
            .read(cx)
            .is_tool_call_content_visible(tool_call);
        let is_running = tool_call.status() != ToolCallStatus::Completed;
        let files = edited_files(tool_call, cx);
        let (title, operation) = match files.as_slice() {
            [] => {
                let label = tool_call.label.read(cx);
                let title = entry_groups::plain_step_label(
                    label.source(),
                    !label.options().parse_links_only,
                );
                (title, None)
            }
            [file] => (self.path_in_project(&file.path, cx), file.operation),
            files => (format!("{} files", files.len()), None),
        };
        let can_open = files
            .first()
            .is_some_and(|file| file.operation != Some("Deleted"));
        let stats = self.transcript.edit_stats.get(&tool_call.id).copied();
        let tool_call_id = tool_call.id.clone();

        let icon = if is_running {
            Icon::new(IconName::LoadCircle)
                .size(IconSize::Small)
                .color(Color::Accent)
                .with_rotate_animation(2)
                .into_any_element()
        } else {
            Icon::new(IconName::Pencil)
                .size(IconSize::Small)
                .color(Color::Accent)
                .into_any_element()
        };
        let header = h_flex()
            .id(("edit-card-header", entry_ix))
            .debug_selector(move || format!("edit-card-header-{entry_ix}"))
            .w_full()
            .px_2()
            .py_1()
            .gap_2()
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().colors().element_hover.opacity(0.5)))
            .child(icon)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(
                        Label::new(title)
                            .size(LabelSize::Small)
                            .buffer_font(cx)
                            .truncate_start(),
                    )
                    .when_some(operation, |this, operation| {
                        this.child(
                            Label::new(operation)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    }),
            )
            .when_some(stats, |this, stats| {
                this.child(DiffStat::new(
                    ("edit-card-stats", entry_ix),
                    stats.lines_added as usize,
                    stats.lines_removed as usize,
                ))
            })
            .when(can_open, |this| {
                this.child(
                    Button::new(("open-edited-file", entry_ix), "Open")
                        .label_size(LabelSize::Small)
                        .color(Color::Muted)
                        .tooltip(Tooltip::text("Open File"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_edited_file(entry_ix, window, cx);
                        })),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.entry_view_state.update(cx, |state, _cx| {
                    state.toggle_tool_call_expansion(&tool_call_id);
                });
                this.materialize_tool_call_views(entry_ix, window, cx);
                this.refresh_thread_search(window, cx);
                cx.notify();
            }));

        let is_waiting_for_diff =
            is_running && tool_call.content().is_empty() && self.as_native_connection(cx).is_some();
        let content =
            is_open.then(|| {
                if is_waiting_for_diff {
                    return self.render_diff_loading(cx);
                }
                v_flex()
                    .children(tool_call.content().iter().enumerate().map(
                        |(content_ix, content)| {
                            let output_id = SharedString::from(format!(
                                "tool-call-output-{entry_ix}-{content_ix}"
                            ));
                            div()
                                .id(output_id.clone())
                                .debug_selector(move || output_id.to_string())
                                .child(
                                    self.render_single_file_patch(entry_ix, content, cx)
                                        .unwrap_or_else(|| {
                                            self.render_tool_call_content(
                                                active_session_id,
                                                entry_ix,
                                                content,
                                                content_ix,
                                                tool_call,
                                                true,
                                                false,
                                                focus_handle,
                                                window,
                                                cx,
                                            )
                                        }),
                                )
                        },
                    ))
                    .into_any_element()
            });

        v_flex()
            .my_1p5()
            .mx_5()
            .rounded_md()
            .border_1()
            .border_color(self.tool_card_border_color(cx))
            .bg(cx.theme().colors().editor_background)
            .overflow_hidden()
            .child(header)
            .children(content)
    }

    /// The card's header already names the file, so only its changed lines are left to show.
    fn render_single_file_patch(
        &self,
        entry_ix: usize,
        content: &ToolCallContent,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let ToolCallContent::DiffPatch { render, .. } = content else {
            return None;
        };
        let [file] = render.files.as_slice() else {
            return None;
        };
        if file.hunks.is_empty() || render.fallback.is_some() {
            return None;
        }
        let entry_view_state = self.entry_view_state.read(cx);
        let entry = entry_view_state.entry(entry_ix)?;
        let editors = file
            .hunks
            .iter()
            .filter_map(|hunk| entry.editor_for_patch_hunk(&hunk.buffer));
        Some(
            v_flex()
                .children(editors.map(|editor| {
                    div()
                        .border_t_1()
                        .border_color(self.tool_card_border_color(cx))
                        .child(editor)
                }))
                .into_any_element(),
        )
    }

    fn path_in_project(&self, path: &Path, cx: &App) -> String {
        self.thread
            .read(cx)
            .work_dirs()
            .and_then(|work_dirs| {
                work_dirs
                    .paths()
                    .iter()
                    .find_map(|work_dir| path.strip_prefix(work_dir).ok())
            })
            .filter(|relative_path| !relative_path.as_os_str().is_empty())
            .unwrap_or(path)
            .display()
            .to_string()
    }

    fn open_edited_file(&mut self, entry_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(AgentThreadEntry::ToolCall(tool_call)) =
            self.thread.read(cx).entries().get(entry_ix)
        else {
            return;
        };
        if !tool_call.locations.is_empty() {
            self.open_tool_call_location(entry_ix, 0, window, cx);
            return;
        }
        // Patches can come without a location.
        if let Some(file) = edited_files(tool_call, cx).into_iter().next() {
            let path = file.path.to_string_lossy().into_owned();
            self.open_diff_location(&path, Point::zero(), false, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_patch_line_stats() {
        let stats = |patch| {
            let stats = patch_line_stats(patch);
            (stats.lines_added, stats.lines_removed)
        };
        assert_eq!(stats(""), (0, 0));
        assert_eq!(
            stats(
                "diff --git a/one b/one\n--- a/one\n+++ b/one\n@@ -1,3 +1,4 @@ fn main()\n same\n-old\n+new\n+more\n same\n"
            ),
            (2, 1)
        );
        assert_eq!(stats("@@ -10 +10 @@\n-before\n+after\n"), (1, 1));
        assert_eq!(
            stats("@@ -1 +1 @@\n-old\n\\ No newline at end of file\n+new\n"),
            (1, 1)
        );
    }

    #[test]
    fn test_patch_line_stats_with_lines_that_look_like_headers() {
        let patch = "--- a/one\n+++ b/one\n@@ -1,2 +1 @@\n--- comment\n-@@ -1 +1 @@\n+++ counter\n--- a/two\n+++ b/two\n@@ -0,0 +1,2 @@\n+one\n+two\n";
        let stats = patch_line_stats(patch);
        assert_eq!((stats.lines_added, stats.lines_removed), (3, 2));
    }
}
