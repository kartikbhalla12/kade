use std::{
    ffi::OsString,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use collections::{HashMap, HashSet};
use gpui::{App, AppContext as _, SharedString, Task};
use project::agent_server_store::CLAUDE_CONFIG_DIR_VARIABLE;
use serde_json::Value;

use crate::{ClaudeAccount, EnvironmentTask};

const CONTEXT_BEFORE: usize = 40;
const CONTEXT_AFTER: usize = 120;
/// Shorter words are in nearly every chat.
pub const MIN_SEARCH_CHARACTERS: usize = 3;

/// The newest message of a chat that contains the searched text.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatMatch {
    pub excerpt: SharedString,
    /// Where the searched text is in the excerpt.
    pub found: Range<usize>,
    pub is_from_user: bool,
    pub message_count: usize,
}

/// Stops a search that nobody waits for, because reading files can't be interrupted.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl ClaudeAccount {
    /// Where Claude Code keeps the settings and chats of this account.
    pub(crate) fn config_folder(&self) -> PathBuf {
        self.config_folder_with(std::env::var_os(CLAUDE_CONFIG_DIR_VARIABLE))
    }

    /// Claude Code inherits the variable when the account has no folder of its own.
    pub(crate) fn config_folder_with(&self, inherited: Option<OsString>) -> PathBuf {
        match &self.config_dir {
            Some(config_dir) => PathBuf::from(config_dir),
            None => inherited
                .filter(|config_dir| !config_dir.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| paths::home_dir().join(".claude")),
        }
    }

    fn chats_folder(&self) -> PathBuf {
        self.config_folder().join("projects")
    }
}

/// Where the chats of these accounts can be. A closed project has no environment here, so the
/// folder that Kade itself would use is always one of them.
fn chats_folders(
    accounts: &[ClaudeAccount],
    environments: &[HashMap<String, String>],
) -> HashSet<PathBuf> {
    accounts
        .iter()
        .flat_map(|account| {
            environments
                .iter()
                .map(|environment| account.in_environment(environment).chats_folder())
                .chain([account.chats_folder()])
        })
        .collect()
}

/// Finds text in what the user and Claude wrote in these chats. The adapter can't do this, so it
/// reads the files in which Claude Code keeps them.
pub fn search_chats(
    sessions: HashSet<String>,
    query: String,
    environments: Vec<EnvironmentTask>,
    cx: &App,
) -> Task<HashMap<String, ChatMatch>> {
    let accounts = ClaudeAccount::all(cx);
    let executor = cx.background_executor().clone();
    let stopped = Arc::new(AtomicBool::new(false));
    let stop = StopOnDrop(stopped.clone());
    cx.background_spawn(async move {
        let _stop = stop;
        let environments = futures::future::join_all(environments)
            .await
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        let folders = chats_folders(&accounts, &environments);
        let files = folders
            .iter()
            .flat_map(|folder| chat_files(folder, &sessions))
            .collect::<Vec<_>>();
        let workers =
            std::thread::available_parallelism().map_or(2, |count| (count.get() / 2).max(1));
        let query = Arc::<str>::from(query);
        let tasks = (0..workers).map(|worker| {
            let files = files
                .iter()
                .skip(worker)
                .step_by(workers)
                .cloned()
                .collect::<Vec<_>>();
            let query = query.clone();
            let stopped = stopped.clone();
            executor.spawn(async move {
                let mut matches = Vec::new();
                for (session, path) in files {
                    if stopped.load(Ordering::Relaxed) {
                        break;
                    }
                    match std::fs::read_to_string(&path) {
                        Ok(chat) => {
                            matches
                                .extend(find_in_chat(&chat, &query).map(|found| (session, found)));
                        }
                        Err(error) => log::debug!("could not search a chat: {error}"),
                    }
                }
                matches
            })
        });
        let tasks = tasks.collect::<Vec<_>>();
        futures::future::join_all(tasks)
            .await
            .into_iter()
            .flatten()
            .collect()
    })
}

fn chat_files(folder: &Path, sessions: &HashSet<String>) -> Vec<(String, PathBuf)> {
    let read = |folder: &Path| {
        std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect::<Vec<_>>()
    };
    read(folder)
        .iter()
        .flat_map(|project| read(project))
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "jsonl")
        })
        .filter_map(|path| {
            let session = path.file_stem()?.to_str()?.to_string();
            sessions.contains(&session).then_some((session, path))
        })
        .collect()
}

fn find_in_chat(chat: &str, query: &str) -> Option<ChatMatch> {
    // Most chats don't have the text at all, and this finds out without reading every line as
    // JSON. Other scripts can have upper case letters of another length, so they are all read.
    let quick = query
        .chars()
        .all(|character| character.is_ascii() && !matches!(character, '"' | '\\'))
        .then(|| query.to_ascii_lowercase());
    if let Some(quick) = &quick
        && !chat.to_ascii_lowercase().contains(quick.as_str())
    {
        return None;
    }
    let mut newest = None;
    let mut message_count = 0;
    for line in chat.lines() {
        if let Some(quick) = &quick
            && !line.to_ascii_lowercase().contains(quick.as_str())
        {
            continue;
        }
        let Some((is_from_user, text)) = written_text(line) else {
            continue;
        };
        if let Some(position) = find_ignoring_case(&text, query) {
            message_count += 1;
            newest = Some((is_from_user, text, position));
        }
    }
    let (is_from_user, text, position) = newest?;
    let (excerpt, found) = excerpt(&text, position);
    Some(ChatMatch {
        excerpt: excerpt.into(),
        found,
        is_from_user,
        message_count,
    })
}

/// What a person sees as a message, without the output of tools and the notes that Claude Code
/// adds for itself.
fn written_text(line: &str) -> Option<(bool, String)> {
    let message = serde_json::from_str::<Value>(line).ok()?;
    let is_from_user = match message["type"].as_str()? {
        "user" => true,
        "assistant" => false,
        _ => return None,
    };
    let is_hidden = ["isMeta", "isSidechain", "isCompactSummary"]
        .iter()
        .any(|flag| message[*flag] == true);
    if is_hidden {
        return None;
    }
    let is_written = |text: &&str| !is_from_user || !text.trim_start().starts_with('<');
    let text = match &message["message"]["content"] {
        Value::String(text) => Some(text.as_str())
            .filter(is_written)
            .unwrap_or_default()
            .to_string(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .filter(is_written)
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    (!text.is_empty()).then_some((is_from_user, text))
}

fn find_ignoring_case(text: &str, query: &str) -> Option<Range<usize>> {
    let query = query
        .chars()
        .flat_map(char::to_lowercase)
        .collect::<Vec<_>>();
    if query.is_empty() {
        return None;
    }
    text.char_indices().find_map(|(start, _)| {
        let mut expected = query.iter();
        for (offset, character) in text[start..].char_indices() {
            for lowercase in character.to_lowercase() {
                if expected.next() != Some(&lowercase) {
                    return None;
                }
            }
            if expected.as_slice().is_empty() {
                return Some(start..start + offset + character.len_utf8());
            }
        }
        None
    })
}

fn excerpt(text: &str, found: Range<usize>) -> (String, Range<usize>) {
    let on_one_line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let before = &text[..found.start];
    let after = &text[found.end..];
    let start = before
        .char_indices()
        .rev()
        .nth(CONTEXT_BEFORE - 1)
        .map_or(0, |(index, _)| index);
    let end = after
        .char_indices()
        .nth(CONTEXT_AFTER)
        .map_or(after.len(), |(index, _)| index);

    let mut excerpt = String::new();
    if start > 0 {
        excerpt.push('…');
    }
    let before = &before[start..];
    excerpt.push_str(&on_one_line(before));
    if before.ends_with(char::is_whitespace) && !excerpt.is_empty() {
        excerpt.push(' ');
    }
    let found_start = excerpt.len();
    excerpt.push_str(&on_one_line(&text[found]));
    let found = found_start..excerpt.len();
    let is_cut = end < after.len();
    let after = &after[..end];
    if after.starts_with(char::is_whitespace) {
        excerpt.push(' ');
    }
    excerpt.push_str(&on_one_line(after));
    if is_cut {
        excerpt.push('…');
    }
    (excerpt, found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(kind: &str, content: Value) -> String {
        serde_json::json!({ "type": kind, "message": { "content": content } }).to_string()
    }

    fn text(text: &str) -> Value {
        serde_json::json!([{ "type": "text", "text": text }])
    }

    #[test]
    fn test_finds_the_newest_written_message() {
        let chat = [
            line("user", "Fix the Rounding".into()),
            line("assistant", text("The rounding is\nwrong in **cart.js**.")),
            line(
                "user",
                serde_json::json!([{ "type": "tool_result", "content": "rounding" }]),
            ),
            line(
                "user",
                "<task-notification>rounding</task-notification>".into(),
            ),
            r#"{"type":"user","isMeta":true,"message":{"content":"rounding"}}"#.to_string(),
            r#"{"type":"summary","summary":"rounding"}"#.to_string(),
            "not json, but rounding".to_string(),
        ]
        .join("\n");
        let found = find_in_chat(&chat, "ROUNDING").expect("a match");
        assert_eq!(found.excerpt, "The rounding is wrong in **cart.js**.");
        assert_eq!(&found.excerpt[found.found.clone()], "rounding");
        assert!(!found.is_from_user);
        assert_eq!(found.message_count, 2);
        assert_eq!(find_in_chat(&chat, "zebra"), None);
        assert_eq!(find_in_chat(&chat, "notification"), None);
    }

    #[test]
    fn test_finds_quotes_and_other_scripts() {
        let chat = line("user", "Say \"hi\" to ÜBER İstanbul".into());
        for query in ["\"hi\"", "über", "İstanbul"] {
            let found = find_in_chat(&chat, query);
            assert!(found.is_some(), "{query}");
        }
    }

    #[test]
    fn test_excerpt_is_cut_between_characters() {
        let long = format!("{} needle {}", "ä".repeat(300), "ö\n".repeat(300));
        let position = find_ignoring_case(&long, "needle").expect("a match");
        let (excerpt, found) = excerpt(&long, position);
        assert_eq!(&excerpt[found], "needle");
        assert!(excerpt.starts_with('…') && excerpt.ends_with('…'));
        assert!(!excerpt.contains('\n'));
        assert!(excerpt.chars().count() < 200);
    }

    #[test]
    fn test_folder_of_an_account() {
        let account = |config_dir: Option<&str>| ClaudeAccount {
            name: "Claude".into(),
            config_dir: config_dir.map(Into::into),
        };
        let default = paths::home_dir().join(".claude");
        assert_eq!(account(None).config_folder_with(None), default);
        assert_eq!(account(None).config_folder_with(Some("".into())), default);
        let inherited = Some("/inherited".into());
        assert_eq!(
            account(None).config_folder_with(inherited.clone()),
            PathBuf::from("/inherited")
        );
        assert_eq!(
            account(Some("/work")).config_folder_with(inherited),
            PathBuf::from("/work")
        );
    }

    #[test]
    fn test_searches_the_folders_that_projects_choose() {
        let account = |config_dir: Option<&str>| ClaudeAccount {
            name: "Claude".into(),
            config_dir: config_dir.map(Into::into),
        };
        let environment = |config_dir: &str| {
            HashMap::from_iter([(
                CLAUDE_CONFIG_DIR_VARIABLE.to_string(),
                config_dir.to_string(),
            )])
        };
        let accounts = [account(None), account(Some("/work"))];
        let environments = [environment("/project"), environment(""), HashMap::default()];
        assert_eq!(
            chats_folders(&accounts, &environments),
            HashSet::from_iter([
                account(None).chats_folder(),
                PathBuf::from("/project/projects"),
                PathBuf::from("/work/projects"),
            ])
        );
    }

    #[test]
    fn test_reads_only_the_listed_chats() -> anyhow::Result<()> {
        let folder = tempfile::tempdir()?;
        let project = folder.path().join("-project");
        std::fs::create_dir(&project)?;
        for name in ["one.jsonl", "two.jsonl", "one.txt"] {
            std::fs::write(project.join(name), "")?;
        }
        let files = chat_files(folder.path(), &HashSet::from_iter(["one".to_string()]));
        assert_eq!(files, [("one".to_string(), project.join("one.jsonl"))]);
        assert!(chat_files(&folder.path().join("missing"), &HashSet::default()).is_empty());
        Ok(())
    }
}
