//! Applies only some of the changed lines between two texts.

use language::line_diff;
use std::{collections::BTreeSet, ops::Range, sync::Arc};

/// The lines of a diff that an action applies to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectedDiffLines {
    /// Rows of the diff's main buffer.
    pub buffer_rows: BTreeSet<u32>,
    /// Rows of the diff's base text.
    pub base_rows: BTreeSet<u32>,
}

impl SelectedDiffLines {
    pub fn is_empty(&self) -> bool {
        self.buffer_rows.is_empty() && self.base_rows.is_empty()
    }
}

/// Changes `old` into `new`, but only where the changed lines are selected.
///
/// When one side of a modified hunk is selected and the other is not, the other
/// side follows, because replacing a line should not leave both versions. Lines
/// are paired in order when both sides have the same number of them.
pub fn apply_selected_lines(
    old: &str,
    new: &str,
    selected_old: &BTreeSet<u32>,
    selected_new: &BTreeSet<u32>,
) -> String {
    let old_lines = old.split_inclusive('\n').collect::<Vec<_>>();
    let new_lines = new.split_inclusive('\n').collect::<Vec<_>>();
    let mut result = Vec::with_capacity(old_lines.len().max(new_lines.len()));
    let mut copied = 0;

    for (old_rows, new_rows) in line_diff(old, new) {
        let in_old = selected_old
            .range(old_rows.clone())
            .copied()
            .collect::<BTreeSet<_>>();
        let in_new = selected_new
            .range(new_rows.clone())
            .copied()
            .collect::<BTreeSet<_>>();
        let (removed, added) = match (in_old.is_empty(), in_new.is_empty()) {
            (false, true) => {
                let added = counterpart_rows(&in_old, &old_rows, &new_rows);
                (in_old, added)
            }
            (true, false) => (counterpart_rows(&in_new, &new_rows, &old_rows), in_new),
            _ => (in_old, in_new),
        };

        result.extend(rows(&old_lines, copied..old_rows.start));
        let mut added_rows = added.into_iter().peekable();
        for row in old_rows.clone() {
            if !removed.contains(&row) {
                result.extend(rows(&old_lines, row..row + 1));
                continue;
            }
            // Keep a replaced line in place when only some of a hunk is applied.
            let offset = row - old_rows.start;
            while let Some(added_row) =
                added_rows.next_if(|added_row| added_row - new_rows.start <= offset)
            {
                result.extend(rows(&new_lines, added_row..added_row + 1));
            }
        }
        for added_row in added_rows {
            result.extend(rows(&new_lines, added_row..added_row + 1));
        }
        copied = old_rows.end;
    }
    result.extend(rows(&old_lines, copied..old_lines.len() as u32));
    join_lines(&result)
}

/// Maps rows of `from` to the same lines in `to`. Rows that changed have no
/// counterpart and are left out.
pub fn map_unchanged_rows(from: &str, to: &str, selected: &BTreeSet<u32>) -> BTreeSet<u32> {
    let changes = line_diff(from, to);
    let mut mapped = BTreeSet::new();
    for row in selected {
        let following = changes.partition_point(|(from_rows, _)| from_rows.end <= *row);
        if changes
            .get(following)
            .is_some_and(|(from_rows, _)| from_rows.contains(row))
        {
            continue;
        }
        let (from_start, to_start) = following
            .checked_sub(1)
            .and_then(|previous| changes.get(previous))
            .map_or((0, 0), |(from_rows, to_rows)| (from_rows.end, to_rows.end));
        mapped.insert(to_start + (row - from_start));
    }
    mapped
}

/// The rows of `base` that the given rows of `text` came from, or `None` when
/// they are all new. Changed lines count as coming from what they replaced.
pub fn base_rows_for_rows(base: &str, text: &str, rows: Range<u32>) -> Option<Range<u32>> {
    let unchanged = map_unchanged_rows(text, base, &rows.clone().collect());
    let changed = line_diff(base, text)
        .into_iter()
        .filter(|(base_rows, text_rows)| {
            !base_rows.is_empty() && text_rows.start < rows.end && rows.start < text_rows.end
        })
        .map(|(base_rows, _)| base_rows);
    unchanged
        .into_iter()
        .map(|row| row..row + 1)
        .chain(changed)
        .reduce(|a, b| a.start.min(b.start)..a.end.max(b.end))
}

/// The edits that turn `old` into `new`, as whole lines, in order.
pub fn line_edits(old: &str, new: &str) -> Vec<(Range<usize>, Arc<str>)> {
    let old_offsets = line_offsets(old);
    let new_offsets = line_offsets(new);
    line_diff(old, new)
        .into_iter()
        .map(|(old_rows, new_rows)| {
            let old_range = byte_range(&old_offsets, old_rows, old.len());
            let new_range = byte_range(&new_offsets, new_rows, new.len());
            (old_range, Arc::from(new.get(new_range).unwrap_or_default()))
        })
        .collect()
}

fn counterpart_rows(
    selected: &BTreeSet<u32>,
    selected_side: &Range<u32>,
    other_side: &Range<u32>,
) -> BTreeSet<u32> {
    if selected_side.len() == other_side.len() {
        selected
            .iter()
            .map(|row| other_side.start + (row - selected_side.start))
            .collect()
    } else {
        other_side.clone().collect()
    }
}

fn rows<'a>(lines: &'a [&'a str], range: Range<u32>) -> impl Iterator<Item = &'a str> {
    lines
        .get(range.start as usize..range.end as usize)
        .unwrap_or_default()
        .iter()
        .copied()
}

/// The last line of a text may have no newline, but needs one once another line
/// follows it.
fn join_lines(lines: &[&str]) -> String {
    let mut text = String::with_capacity(lines.iter().map(|line| line.len() + 1).sum());
    for line in lines {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(line);
    }
    text
}

fn line_offsets(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(index, _)| index + 1))
        .collect()
}

fn byte_range(offsets: &[usize], rows: Range<u32>, len: usize) -> Range<usize> {
    let offset = |row: u32| offsets.get(row as usize).copied().unwrap_or(len);
    offset(rows.start)..offset(rows.end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng as _, rngs::StdRng};

    fn apply(old: &str, new: &str, old_rows: &[u32], new_rows: &[u32]) -> String {
        apply_selected_lines(
            old,
            new,
            &old_rows.iter().copied().collect(),
            &new_rows.iter().copied().collect(),
        )
    }

    #[test]
    fn test_added_and_deleted_lines() {
        assert_eq!(apply("a\nd\n", "a\nb\nc\nd\n", &[], &[2]), "a\nc\nd\n");
        assert_eq!(apply("a\nb\nc\nd\n", "a\nd\n", &[1], &[]), "a\nc\nd\n");
        // Unchanged lines in the selection make no difference.
        assert_eq!(apply("a\nd\n", "a\nb\nd\n", &[], &[0, 1, 2]), "a\nb\nd\n");
        assert_eq!(apply("a\nd\n", "a\nb\nd\n", &[], &[0, 2]), "a\nd\n");
    }

    #[test]
    fn test_modified_lines() {
        // With as many lines on both sides, each replaces its counterpart.
        assert_eq!(apply("a\nb\nc\n", "A\nB\nC\n", &[], &[1]), "a\nB\nc\n");
        assert_eq!(apply("a\nb\nc\n", "A\nB\nC\n", &[2], &[]), "a\nb\nC\n");
        // Otherwise the whole other side is replaced.
        assert_eq!(
            apply("a\nb\nc\n", "a\nB1\nB2\nc\n", &[], &[1]),
            "a\nB1\nc\n"
        );
        // Selecting lines on both sides applies exactly those.
        assert_eq!(
            apply("a\nb\nc\n", "A\nB\nC\n", &[0], &[0, 1]),
            "A\nb\nc\nB\n"
        );
    }

    #[test]
    fn test_missing_final_newline() {
        assert_eq!(apply("a", "a\nb\nc", &[], &[0, 1]), "a\nb\n");
        assert_eq!(apply("", "a\nb", &[], &[1]), "b");
        assert_eq!(apply("a\nb", "", &[0], &[]), "b");
    }

    #[test]
    fn test_map_unchanged_rows() {
        let selected = [0, 1, 2, 3].into_iter().collect();
        assert_eq!(
            map_unchanged_rows("a\nb\nc\nd\n", "x\na\nc\nd\n", &selected),
            [1, 2, 3].into_iter().collect()
        );
    }

    #[test]
    fn test_base_rows_for_rows() {
        let base = "a\nb\nc\nd\n";
        let text = "new\na\nB\nc\nd\nnew\n";
        assert_eq!(base_rows_for_rows(base, text, 0..1), None);
        assert_eq!(base_rows_for_rows(base, text, 0..2), Some(0..1));
        assert_eq!(base_rows_for_rows(base, text, 2..3), Some(1..2));
        assert_eq!(base_rows_for_rows(base, text, 2..5), Some(1..4));
        assert_eq!(base_rows_for_rows(base, text, 5..6), None);
        assert_eq!(base_rows_for_rows("", text, 0..6), None);
    }

    #[gpui::test(iterations = 200)]
    fn test_random_selections(mut rng: StdRng) {
        let mut text = || {
            (0..rng.random_range(0..12))
                .map(|_| ["a\n", "b\n", "c\n", "d\n"][rng.random_range(0..4)])
                .collect::<String>()
        };
        let old = text();
        let new = text();
        let all = (0..12).collect::<BTreeSet<_>>();
        let none = BTreeSet::new();
        assert_eq!(apply_selected_lines(&old, &new, &all, &all), new);
        assert_eq!(apply_selected_lines(&old, &new, &none, &none), old);

        let mut edited = old.clone();
        for (range, replacement) in line_edits(&old, &new).into_iter().rev() {
            edited.replace_range(range, &replacement);
        }
        assert_eq!(edited, new);
    }
}
