use collections::HashSet;
use std::{ops::Range, path::PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StepKind {
    Thinking,
    Read,
    Search,
    Fetch,
    Command,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StepStatus {
    Running,
    /// The tool call ended, but the process that it started still runs.
    Background,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Step {
    pub kind: StepKind,
    pub status: StepStatus,
    /// Set for reads, so that reading a file twice counts as one file.
    pub file: Option<PathBuf>,
}

/// What grouping needs to know about a transcript entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum EntryDescription {
    /// Draws nothing, so it doesn't split a group.
    Blank,
    /// Always shown, and ends the group before it.
    Visible,
    Step(Step),
}

/// A run of steps that is drawn as one line by its first entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EntryGroup {
    /// Starts and ends at a step, but can have blank entries in between.
    pub range: Range<usize>,
    /// Whether something visible follows, so no more steps can join the group.
    pub is_finished: bool,
}

pub(super) fn group_entries<'a>(
    entries: impl IntoIterator<Item = &'a EntryDescription>,
) -> Vec<EntryGroup> {
    let mut groups = Vec::new();
    let mut current: Option<Range<usize>> = None;
    for (entry_ix, entry) in entries.into_iter().enumerate() {
        match entry {
            EntryDescription::Blank => {}
            EntryDescription::Step(_) => match &mut current {
                Some(range) => range.end = entry_ix + 1,
                None => current = Some(entry_ix..entry_ix + 1),
            },
            EntryDescription::Visible => {
                if let Some(range) = current.take() {
                    groups.push(EntryGroup {
                        range,
                        is_finished: true,
                    });
                }
            }
        }
    }
    if let Some(range) = current {
        groups.push(EntryGroup {
            range,
            is_finished: false,
        });
    }
    groups
}

/// `groups` must be sorted by position, as [`group_entries`] returns them.
pub(super) fn group_containing(groups: &[EntryGroup], entry_ix: usize) -> Option<&EntryGroup> {
    let group_ix = groups.partition_point(|group| group.range.end <= entry_ix);
    groups
        .get(group_ix)
        .filter(|group| group.range.contains(&entry_ix))
}

/// Describes finished steps in one line, such as "Read 6 files, searched twice, ran 1 command".
pub(super) fn summarize_steps<'a>(steps: impl IntoIterator<Item = &'a Step>) -> String {
    let mut files = HashSet::default();
    let mut unnamed_reads = 0;
    let mut searches = 0;
    let mut fetches = 0;
    let mut commands = 0;
    let mut other_tools = 0;
    let mut failures = 0;
    let mut running = 0;
    for step in steps {
        if step.status == StepStatus::Background {
            running += 1;
            continue;
        }
        match step.kind {
            StepKind::Thinking => {}
            StepKind::Read => match &step.file {
                Some(file) => {
                    files.insert(file);
                }
                None => unnamed_reads += 1,
            },
            StepKind::Search => searches += 1,
            StepKind::Fetch => fetches += 1,
            StepKind::Command => commands += 1,
            StepKind::Other => other_tools += 1,
        }
        if step.status == StepStatus::Failed {
            failures += 1;
        }
    }

    let mut parts = Vec::new();
    parts.extend(count_phrase(
        "read",
        files.len() + unnamed_reads,
        "file",
        "files",
    ));
    match searches {
        0 => {}
        1 => parts.push("searched once".to_string()),
        2 => parts.push("searched twice".to_string()),
        _ => parts.push(format!("searched {searches} times")),
    }
    parts.extend(count_phrase("fetched", fetches, "page", "pages"));
    parts.extend(count_phrase("ran", commands, "command", "commands"));
    parts.extend(count_phrase("used", other_tools, "tool", "tools"));
    if parts.is_empty() && running == 0 {
        parts.push("thought".to_string());
    }
    if failures > 0 {
        parts.push(format!("{failures} failed"));
    }
    if running > 0 {
        parts.push(format!("{running} still running"));
    }

    let summary = parts.join(", ");
    let mut characters = summary.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => summary,
    }
}

fn count_phrase(verb: &str, count: usize, singular: &str, plural: &str) -> Option<String> {
    match count {
        0 => None,
        1 => Some(format!("{verb} 1 {singular}")),
        _ => Some(format!("{verb} {count} {plural}")),
    }
}

/// The first line of a message, or `None` if the message is so short that folding it would not
/// save any space.
pub(super) fn message_preview(source: &str) -> Option<String> {
    const MAX_UNFOLDED_LINES: usize = 2;
    const MAX_UNFOLDED_CHARACTERS: usize = 200;

    let mut lines = source.lines().filter(|line| !line.trim().is_empty());
    let first_line = lines.next()?;
    let is_short =
        lines.count() < MAX_UNFOLDED_LINES && source.chars().nth(MAX_UNFOLDED_CHARACTERS).is_none();
    if is_short {
        return None;
    }
    let first_line = first_line.trim_start_matches(['#', '>', ' ']);
    Some(plain_step_label(first_line, true).replace("**", ""))
}

/// Reduces a tool call's label to one line without Markdown syntax.
pub(super) fn plain_step_label(source: &str, is_markdown: bool) -> String {
    let line = source
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("```"))
        .unwrap_or_default();
    if !is_markdown {
        return line.to_string();
    }
    let mut label = String::with_capacity(line.len());
    let mut characters = line.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '`' => {}
            '\\' => match characters.next_if(|next| next.is_ascii_punctuation()) {
                Some(escaped) => label.push(escaped),
                None => label.push('\\'),
            },
            _ => label.push(character),
        }
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(kind: StepKind) -> EntryDescription {
        EntryDescription::Step(done(kind))
    }

    fn done(kind: StepKind) -> Step {
        Step {
            kind,
            status: StepStatus::Done,
            file: None,
        }
    }

    fn read(file: &str) -> Step {
        Step {
            file: Some(file.into()),
            ..done(StepKind::Read)
        }
    }

    fn ranges(entries: &[EntryDescription]) -> Vec<(Range<usize>, bool)> {
        group_entries(entries)
            .into_iter()
            .map(|group| (group.range, group.is_finished))
            .collect()
    }

    #[test]
    fn test_nothing_to_group() {
        use EntryDescription::{Blank, Visible};
        assert!(ranges(&[]).is_empty());
        assert!(ranges(&[Visible, Visible]).is_empty());
        assert!(ranges(&[Blank, Blank]).is_empty());
    }

    #[test]
    fn test_groups_unbroken_runs_of_mixed_steps() {
        use EntryDescription::Visible;
        assert_eq!(
            ranges(&[
                Visible,
                step(StepKind::Thinking),
                step(StepKind::Read),
                step(StepKind::Command),
                Visible,
                Visible,
                step(StepKind::Search),
                Visible,
            ]),
            [(1..4, true), (6..7, true)]
        );
    }

    #[test]
    fn test_permission_in_the_middle_splits_a_group_until_it_is_answered() {
        use EntryDescription::Visible;
        let mut entries = vec![
            Visible,
            step(StepKind::Read),
            Visible,
            step(StepKind::Search),
        ];
        assert_eq!(ranges(&entries), [(1..2, true), (3..4, false)]);

        entries[2] = step(StepKind::Command);
        assert_eq!(ranges(&entries), [(1..4, false)]);
    }

    #[test]
    fn test_last_group_is_unfinished_until_something_visible_follows() {
        use EntryDescription::{Blank, Visible};
        let mut entries = vec![Visible, step(StepKind::Read), Blank];
        assert_eq!(ranges(&entries), [(1..2, false)]);

        entries.push(step(StepKind::Read));
        assert_eq!(ranges(&entries), [(1..4, false)]);

        entries.push(Visible);
        assert_eq!(ranges(&entries), [(1..4, true)]);
    }

    #[test]
    fn test_blank_entries_are_not_at_the_edges_of_a_group() {
        use EntryDescription::{Blank, Visible};
        assert_eq!(
            ranges(&[
                Blank,
                step(StepKind::Read),
                Blank,
                step(StepKind::Read),
                Blank,
                Visible
            ]),
            [(1..4, true)]
        );
    }

    #[test]
    fn test_finds_the_group_of_an_entry() {
        use EntryDescription::Visible;
        let groups = group_entries(&[
            step(StepKind::Read),
            step(StepKind::Read),
            Visible,
            step(StepKind::Read),
        ]);
        let start_of =
            |entry_ix| group_containing(&groups, entry_ix).map(|group| group.range.start);
        assert_eq!(start_of(0), Some(0));
        assert_eq!(start_of(1), Some(0));
        assert_eq!(start_of(2), None);
        assert_eq!(start_of(3), Some(3));
        assert_eq!(start_of(4), None);
        assert_eq!(group_containing(&[], 0), None);
    }

    #[test]
    fn test_summary_uses_singular_and_plural() {
        assert_eq!(summarize_steps(&[read("a")]), "Read 1 file");
        assert_eq!(summarize_steps(&[done(StepKind::Search)]), "Searched once");
        assert_eq!(summarize_steps(&[done(StepKind::Fetch)]), "Fetched 1 page");
        assert_eq!(summarize_steps(&[done(StepKind::Command)]), "Ran 1 command");
        assert_eq!(summarize_steps(&[done(StepKind::Other)]), "Used 1 tool");
        assert_eq!(
            summarize_steps(&[
                done(StepKind::Command),
                done(StepKind::Search),
                read("a"),
                done(StepKind::Search),
                read("b"),
                done(StepKind::Fetch),
                done(StepKind::Fetch),
                done(StepKind::Other),
                done(StepKind::Other),
            ]),
            "Read 2 files, searched twice, fetched 2 pages, ran 1 command, used 2 tools"
        );
        assert_eq!(
            summarize_steps(std::iter::repeat_n(&done(StepKind::Search), 4)),
            "Searched 4 times"
        );
    }

    #[test]
    fn test_summary_counts_each_file_once() {
        assert_eq!(
            summarize_steps(&[read("a"), read("b"), read("a"), done(StepKind::Read)]),
            "Read 3 files"
        );
    }

    #[test]
    fn test_summary_mentions_thinking_only_when_nothing_else_happened() {
        assert_eq!(summarize_steps(&[done(StepKind::Thinking)]), "Thought");
        assert_eq!(
            summarize_steps(&[done(StepKind::Thinking), read("a")]),
            "Read 1 file"
        );
    }

    #[test]
    fn test_summary_counts_failures() {
        let failed = Step {
            status: StepStatus::Failed,
            ..read("a")
        };
        assert_eq!(
            summarize_steps(&[failed, read("b")]),
            "Read 2 files, 1 failed"
        );
    }

    #[test]
    fn test_summary_counts_background_commands_as_running() {
        let background = Step {
            status: StepStatus::Background,
            ..done(StepKind::Command)
        };
        assert_eq!(
            summarize_steps(std::slice::from_ref(&background)),
            "1 still running"
        );
        assert_eq!(
            summarize_steps(&[background, done(StepKind::Command), done(StepKind::Command)]),
            "Ran 2 commands, 1 still running"
        );
    }

    #[test]
    fn test_only_long_messages_have_a_preview() {
        assert_eq!(message_preview(""), None);
        assert_eq!(message_preview("Found it"), None);
        assert_eq!(message_preview("Found it\n\nIn `main.rs`"), None);
        assert_eq!(
            message_preview("## **Report** on `main.rs`\n\nOne\n\nTwo").as_deref(),
            Some("Report on main.rs")
        );
        let long_line = "é".repeat(201);
        assert_eq!(message_preview(&long_line), Some(long_line));
    }

    #[test]
    fn test_plain_step_label() {
        assert_eq!(
            plain_step_label("Read `src/my\\_file.rs`\nmore", true),
            "Read src/my_file.rs"
        );
        assert_eq!(
            plain_step_label("```\nnpm test login\n```", false),
            "npm test login"
        );
        assert_eq!(plain_step_label("grep `a\\.b`", false), "grep `a\\.b`");
        assert_eq!(plain_step_label("", true), "");
    }
}
