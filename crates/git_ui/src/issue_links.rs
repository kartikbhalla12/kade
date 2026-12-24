use std::ops::Range;

use gpui::{AnyElement, App, ClickEvent, ElementId, FontWeight, SharedString, prelude::*};
use project::project_settings::ProjectSettings;
use settings::Settings as _;
use ui::{Tooltip, prelude::*};
use zed_actions::jira::OpenIssue;

fn browse_url(base: &str, issue: &str) -> String {
    format!("{}/browse/{issue}", base.trim_end_matches('/'))
}

/// Finds Jira issue keys such as `ABC-123`. Keys that are part of a longer
/// word, path, URL or code span are left out.
fn issue_keys(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut keys = Vec::new();
    let mut index = 0;
    while let Some(byte) = bytes.get(index) {
        if !byte.is_ascii_alphanumeric() {
            index += 1;
            continue;
        }
        let start = index;
        let count = |from: usize, matches: fn(&u8) -> bool| {
            bytes
                .iter()
                .skip(from)
                .take_while(|byte| matches(byte))
                .count()
        };
        let word_end = start + count(start, u8::is_ascii_alphanumeric);
        index = word_end;

        let is_project = byte.is_ascii_uppercase()
            && word_end - start >= 2
            && bytes
                .iter()
                .take(word_end)
                .skip(start)
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit());
        if !is_project || bytes.get(word_end) != Some(&b'-') {
            continue;
        }
        let digits = count(word_end + 1, u8::is_ascii_digit);
        if digits == 0 {
            continue;
        }
        let end = word_end + 1 + digits;
        let starts_cleanly = text.get(..start).is_some_and(|before| {
            !before.chars().next_back().is_some_and(|character| {
                character.is_alphanumeric() || "/-_.@#=&`".contains(character)
            })
        });
        let ends_cleanly = text.get(end..).is_some_and(|after| {
            let mut after = after.chars();
            match after.next() {
                Some('-' | '.') => !after.next().is_some_and(char::is_alphanumeric),
                Some(character) => !character.is_alphanumeric() && !"_/`".contains(character),
                None => true,
            }
        });
        if starts_cleanly && ends_cleanly {
            keys.push(start..end);
        }
        index = end;
    }
    keys
}

/// The key of the issue that a link to the Jira site opens, unless the link is for
/// a part of the issue, such as a comment.
fn linked_issue<'a>(url: &'a str, base: &str) -> Option<&'a str> {
    let site = base.trim_start_matches("https://").trim_end_matches('/');
    let key = url
        .trim_start_matches("https://")
        .strip_prefix(site)?
        .strip_prefix("/browse/")?;
    let is_key = issue_keys(key).first() == Some(&(0..key.len()));
    is_key.then_some(key)
}

/// Opens a link in a commit message. Issues open in a tab, and the rest in the browser.
pub(crate) fn open_link(url: SharedString, window: &mut Window, cx: &mut App) {
    let issue = ProjectSettings::get_global(cx)
        .git
        .jira_url
        .as_deref()
        .and_then(|base| linked_issue(&url, base))
        .map(SharedString::new);
    match issue {
        Some(key) => window.dispatch_action(Box::new(OpenIssue { key }), cx),
        None => cx.open_url(&url),
    }
}

/// Turns the issue keys in a commit message into Markdown links.
pub(crate) fn link_issues_in_markdown(message: SharedString, cx: &App) -> SharedString {
    match ProjectSettings::get_global(cx).git.jira_url.as_deref() {
        Some(base) => link_issues(&message, base).into(),
        None => message,
    }
}

fn link_issues(message: &str, base: &str) -> String {
    let mut linked = String::with_capacity(message.len());
    let mut in_code_block = false;
    for line in message.split_inclusive('\n') {
        let is_fence = line.trim_start().starts_with("```");
        if is_fence {
            in_code_block = !in_code_block;
        }
        if is_fence || in_code_block || line.starts_with("    ") || line.starts_with('\t') {
            linked.push_str(line);
            continue;
        }
        let mut copied = 0;
        for key in issue_keys(line) {
            let (Some(between), Some(before), Some(issue), Some(after)) = (
                line.get(copied..key.start),
                line.get(..key.start),
                line.get(key.clone()),
                line.get(key.end..),
            ) else {
                continue;
            };
            let in_code_span = before.matches('`').count() % 2 == 1;
            let is_link_text = after.find(']').is_some_and(|close| {
                after
                    .get(close..)
                    .is_some_and(|rest| rest.starts_with("]("))
            }) && before.rfind('[') > before.rfind(']');
            linked.push_str(between);
            if in_code_span || is_link_text {
                linked.push_str(issue);
            } else {
                linked.push_str(&format!("[{issue}]({})", browse_url(base, issue)));
            }
            copied = key.end;
        }
        linked.push_str(line.get(copied..).unwrap_or_default());
    }
    linked
}

/// A commit's subject on one line, with its first issue key opening the issue.
pub(crate) fn linked_subject(
    id: impl Into<ElementId>,
    subject: SharedString,
    size: LabelSize,
    is_bold: bool,
    cx: &App,
) -> AnyElement {
    let label = |text: String| {
        Label::new(text)
            .size(size)
            .when(is_bold, |label| label.weight(FontWeight::BOLD))
    };
    let has_jira = ProjectSettings::get_global(cx).git.jira_url.is_some();
    let link = issue_keys(&subject)
        .into_iter()
        .next()
        .filter(|_| has_jira)
        .and_then(|key| {
            Some((
                subject.get(..key.start)?.to_string(),
                subject.get(key.clone())?.to_string(),
                subject.get(key.end..)?.to_string(),
            ))
        });
    let Some((before, issue, after)) = link else {
        return label(subject.to_string()).truncate().into_any_element();
    };

    h_flex()
        .min_w_0()
        .overflow_hidden()
        .when(!before.is_empty(), |this| {
            this.child(div().flex_none().child(label(before).single_line()))
        })
        .child(
            div()
                .id(id)
                .flex_none()
                .cursor_pointer()
                .child(label(issue.clone()).color(Color::Accent).underline())
                .tooltip(Tooltip::text(format!("Open {issue}")))
                .on_click(move |_: &ClickEvent, window, cx| {
                    // The row behind the link opens the commit.
                    cx.stop_propagation();
                    let key = SharedString::from(&issue);
                    window.dispatch_action(Box::new(OpenIssue { key }), cx);
                }),
        )
        .child(div().min_w_0().child(label(after).truncate()))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(text: &str) -> Vec<&str> {
        issue_keys(text)
            .into_iter()
            .filter_map(|range| text.get(range))
            .collect()
    }

    #[test]
    fn test_issue_keys() {
        assert_eq!(keys("FIX: ABC-123 - Fix the page"), ["ABC-123"]);
        assert_eq!(
            keys("[AB2-1] and (XY-22), XY-3."),
            ["AB2-1", "XY-22", "XY-3"]
        );
        assert_eq!(keys("é ABC-1 é"), ["ABC-1"]);
        for text in [
            "abc-1",
            "A-1",
            "ABC-",
            "ABC-1a",
            "xABC-1",
            "https://example.com/browse/ABC-1",
            "fix/ABC-1-page",
            "ABC-1-page",
            "ABC-1.2",
        ] {
            assert!(keys(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn test_linked_issue() {
        for base in ["https://jira.test", "https://jira.test/", "jira.test"] {
            assert_eq!(
                linked_issue("https://jira.test/browse/ABC-1", base),
                Some("ABC-1"),
                "{base}"
            );
        }
        for url in [
            "https://jira.test/browse/ABC",
            "https://jira.test/browse/ABC-1?focusedCommentId=2",
            "https://jira.test/browse/ABC-1/ABC-2",
            "https://jira.test/projects/ABC",
            "https://jira.test.evil.test/browse/ABC-1",
            "https://example.com/browse/ABC-1",
        ] {
            assert_eq!(linked_issue(url, "https://jira.test"), None, "{url}");
        }
    }

    #[test]
    fn test_link_issues_in_markdown() {
        let link = |text| link_issues(text, "https://jira.test/");
        assert_eq!(
            link("FIX: ABC-1 - a\n\nSee ABC-2."),
            "FIX: [ABC-1](https://jira.test/browse/ABC-1) - a\n\n\
             See [ABC-2](https://jira.test/browse/ABC-2)."
        );
        for unchanged in [
            "no issue",
            "`git log ABC-1 x`",
            "[about ABC-1 here](https://example.com)",
            "```\nABC-1 x\n```\n",
            "    ABC-1 x",
        ] {
            assert_eq!(link(unchanged), unchanged);
        }
    }
}
