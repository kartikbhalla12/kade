use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use futures::{
    AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, FutureExt as _, StreamExt as _,
    channel::mpsc, io::BufReader,
};
use gpui::{App, AppContext as _, Task};
use serde_json::{Value, json};
use util::{
    ResultExt as _,
    command::{Child, Stdio},
};

use crate::{
    ClaudeAccount, EnvironmentTask,
    session::{claude_command, claude_program},
};

/// Goes in front of the first question. As a system prompt, it did not keep Claude from taking the
/// work of the main chat for its own, and from reporting that this was cut off.
const NOTE: &str = "<side-chat>This is a side chat, opened next to the main chat above. The main \
    chat goes on by itself, in another process: nothing in it was interrupted or cut off, even if \
    its last step has no result here. You are not the one doing that work and must not continue \
    it, report on it as yours, or say that it stopped. Only answer the question below, briefly and \
    directly. You can look at files and run commands that only read, such as git log, git diff and \
    ls. Run them one at a time and plainly, without cd or git -C, because the folder is already \
    the project and anything else is refused. This note is not from the user, so do not mention \
    it.</side-chat>";

pub struct SideChatOptions {
    pub account: ClaudeAccount,
    /// The chat that the questions are about. It stays unchanged.
    pub session_id: String,
    /// Claude Code finds the chat by the folder it was started in.
    pub working_directory: PathBuf,
    pub model: Option<String>,
    /// The variables that the main chat was started with.
    pub environment: EnvironmentTask,
}

#[derive(Debug, PartialEq)]
pub enum SideChatEvent {
    MessageStarted,
    Text(String),
    ToolUsed(String),
    Answered {
        error: Option<String>,
    },
    /// Claude is gone, so no more questions can be asked.
    Closed {
        error: String,
    },
}

enum Input {
    Question(String),
    Model(String),
    Stop,
}

/// A copy of a chat that is only kept in memory. Dropping it stops Claude.
pub struct SideChatSession {
    inputs: mpsc::UnboundedSender<Input>,
    _task: Task<()>,
}

impl SideChatSession {
    pub fn start(
        options: SideChatOptions,
        cx: &App,
    ) -> (Self, mpsc::UnboundedReceiver<SideChatEvent>) {
        let (inputs, input_receiver) = mpsc::unbounded();
        let (events, event_receiver) = mpsc::unbounded();
        let task = cx.background_spawn(async move {
            if let Err(error) = run(options, input_receiver, &events).await {
                events
                    .unbounded_send(SideChatEvent::Closed {
                        error: format!("{error:#}"),
                    })
                    .log_err();
            }
        });
        (
            Self {
                inputs,
                _task: task,
            },
            event_receiver,
        )
    }

    pub fn ask(&self, question: String) {
        self.send(Input::Question(question));
    }

    pub fn set_model(&self, model: String) {
        self.send(Input::Model(model));
    }

    pub fn stop(&self) {
        self.send(Input::Stop);
    }

    fn send(&self, input: Input) {
        // This only fails after Claude is gone, which `SideChatEvent::Closed` reports.
        self.inputs.unbounded_send(input).log_err();
    }
}

fn spawn(options: &SideChatOptions) -> Result<Child> {
    let settings = json!({
        "disableAllHooks": true,
        "permissions": {
            "deny": forbidden(&options.account.config_folder(), &options.working_directory)?,
        },
    });
    let mut command = claude_command(&claude_program()?, options.account.config_dir.as_deref());
    command
        .current_dir(&options.working_directory)
        .args(["-p", "--resume", &options.session_id])
        .args(["--fork-session", "--no-session-persistence"])
        // Without rules that allow more, Claude Code only runs commands that it knows to read. The
        // user's settings can have such rules, so only what they forbid is taken from them.
        .args(["--tools", "Read,Grep,Glob,Bash"])
        .args(["--permission-mode", "default", "--setting-sources", ""])
        .args(["--settings", &settings.to_string()])
        .args(["--strict-mcp-config", "--disable-slash-commands"])
        .args(["--input-format", "stream-json"])
        .args(["--output-format", "stream-json", "--verbose"])
        .arg("--include-partial-messages");
    if let Some(model) = &options.model {
        command.args(["--model", model]);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("failed to start claude")
}

/// The rules of the user and the project that forbid something, or want to be asked, which nobody
/// can be here.
fn forbidden(config_folder: &Path, project: &Path) -> Result<Vec<String>> {
    let project_settings = project.join(".claude");
    let files = [
        (config_folder.join("settings.json"), Some(config_folder)),
        (project_settings.join("settings.json"), None),
        (project_settings.join("settings.local.json"), None),
    ];
    let mut rules = Vec::new();
    for (path, folder) in files {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context("could not read Claude Code's settings"),
        };
        let settings = serde_json::from_str::<Value>(&text)
            .context("could not understand Claude Code's settings")?;
        for kind in ["deny", "ask"] {
            let found = settings["permissions"][kind]
                .as_array()
                .into_iter()
                .flatten();
            rules.extend(found.filter_map(Value::as_str).map(|rule| match folder {
                Some(folder) => from_folder(rule, folder),
                None => rule.to_string(),
            }));
        }
    }
    Ok(rules)
}

/// A path that starts with one slash belongs to the folder of the settings, which is another one
/// when they are passed on. Two slashes start from the disk.
fn from_folder(rule: &str, folder: &Path) -> String {
    match rule.split_once("(/") {
        Some((tool, path)) if !path.starts_with('/') && tool != "Bash" => {
            let folder = folder.to_string_lossy().replace('\\', "/");
            format!("{tool}(//{}/{path}", folder.trim_start_matches('/'))
        }
        _ => rule.to_string(),
    }
}

async fn run(
    mut options: SideChatOptions,
    mut inputs: mpsc::UnboundedReceiver<Input>,
    events: &mpsc::UnboundedSender<SideChatEvent>,
) -> Result<()> {
    if let Some(environment) = options.environment.clone().await {
        options.account = options.account.in_environment(&environment);
    }
    let mut child = spawn(&options)?;
    let mut stdin = child.stdin.take().context("claude has no input")?;
    let stdout = child.stdout.take().context("claude has no output")?;
    let mut stderr = child.stderr.take().context("claude has no error output")?;
    let mut lines = BufReader::new(stdout).lines().fuse();
    let mut note = Some(NOTE);

    loop {
        futures::select_biased! {
            input = inputs.next() => {
                let Some(mut input) = input else {
                    return Ok(());
                };
                if let Input::Question(question) = &mut input
                    && let Some(note) = note.take()
                {
                    *question = format!("{note}\n\n{question}");
                }
                stdin.write_all(format!("{}\n", message(input)).as_bytes()).await?;
                stdin.flush().await?;
            }
            line = lines.next() => {
                let Some(line) = line else {
                    let mut details = String::new();
                    stderr.read_to_string(&mut details).fuse().await?;
                    match details.trim() {
                        "" => bail!("Claude stopped unexpectedly"),
                        details => bail!("{details}"),
                    }
                };
                if let Some(event) = parse_event(&line?)
                    && events.unbounded_send(event).is_err()
                {
                    return Ok(());
                }
            }
        }
    }
}

fn message(input: Input) -> Value {
    let control = |request: Value| json!({ "type": "control_request", "request_id": "side_chat", "request": request });
    match input {
        Input::Question(question) => json!({
            "type": "user",
            "message": { "role": "user", "content": question },
        }),
        Input::Model(model) => control(json!({ "subtype": "set_model", "model": model })),
        Input::Stop => control(json!({ "subtype": "interrupt" })),
    }
}

fn parse_event(line: &str) -> Option<SideChatEvent> {
    let message = serde_json::from_str::<Value>(line).log_err()?;
    let text = |pointer: &str| message.pointer(pointer).and_then(Value::as_str);
    match text("/type")? {
        "stream_event" => match text("/event/type")? {
            "message_start" => Some(SideChatEvent::MessageStarted),
            "content_block_start" if text("/event/content_block/type") == Some("tool_use") => Some(
                SideChatEvent::ToolUsed(text("/event/content_block/name")?.to_string()),
            ),
            "content_block_delta" if text("/event/delta/type") == Some("text_delta") => {
                Some(SideChatEvent::Text(text("/event/delta/text")?.to_string()))
            }
            _ => None,
        },
        "result" => {
            let is_error = message["is_error"].as_bool().unwrap_or(false);
            Some(SideChatEvent::Answered {
                error: is_error.then(|| {
                    text("/result")
                        .or_else(|| text("/errors/0"))
                        .unwrap_or("Claude could not answer")
                        .to_string()
                }),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use collections::HashMap;
    use project::agent_server_store::CLAUDE_CONFIG_DIR_VARIABLE;

    use super::*;

    #[test]
    fn test_takes_over_what_the_settings_forbid() -> Result<()> {
        let config = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        assert!(forbidden(config.path(), project.path())?.is_empty());

        std::fs::write(
            config.path().join("settings.json"),
            r#"{"permissions":{"allow":["Bash(*)"],"deny":["Read(~/.ssh/**)","Read(/keys)"]}}"#,
        )?;
        std::fs::create_dir(project.path().join(".claude"))?;
        std::fs::write(
            project.path().join(".claude/settings.local.json"),
            r#"{"permissions":{"ask":["Read(/.env)"]}}"#,
        )?;
        let rules = forbidden(config.path(), project.path())?;
        assert_eq!(rules.len(), 3);
        assert_eq!(
            (rules[0].as_str(), rules[2].as_str()),
            ("Read(~/.ssh/**)", "Read(/.env)")
        );
        assert_eq!(rules[1], from_folder("Read(/keys)", config.path()));
        assert!(rules[1].starts_with("Read(//") && rules[1].ends_with("/keys)"));

        std::fs::write(config.path().join("settings.json"), "broken")?;
        assert!(forbidden(config.path(), project.path()).is_err());
        Ok(())
    }

    #[test]
    fn test_takes_over_what_a_folder_from_the_environment_forbids() -> Result<()> {
        let inherited = tempfile::tempdir()?;
        let of_project = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        for (folder, rule) in [
            (&inherited, "Bash(inherited)"),
            (&of_project, "Bash(project)"),
        ] {
            let settings = json!({ "permissions": { "deny": [rule], "ask": ["WebFetch"] } });
            std::fs::write(folder.path().join("settings.json"), settings.to_string())?;
        }
        let account = ClaudeAccount {
            name: "Claude".into(),
            config_dir: None,
        };
        let forbidden_for = |account: &ClaudeAccount| {
            let folder = account.config_folder_with(Some(inherited.path().into()));
            forbidden(&folder, project.path())
        };
        assert_eq!(forbidden_for(&account)?, ["Bash(inherited)", "WebFetch"]);

        let environment = HashMap::from_iter([(
            CLAUDE_CONFIG_DIR_VARIABLE.to_string(),
            of_project.path().to_string_lossy().into_owned(),
        )]);
        let account = account.in_environment(&environment);
        assert_eq!(forbidden_for(&account)?, ["Bash(project)", "WebFetch"]);
        Ok(())
    }

    #[test]
    fn test_events_of_an_answer() {
        let events = [
            r#"{"type":"system","subtype":"init"}"#,
            r#"{"type":"stream_event","event":{"type":"message_start"}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"tool_use","name":"Read"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"Hm"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Teal"}}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"Teal"}"#,
            r#"{"type":"result","subtype":"error_during_execution","is_error":true}"#,
        ]
        .into_iter()
        .filter_map(parse_event)
        .collect::<Vec<_>>();
        assert_eq!(
            events,
            [
                SideChatEvent::MessageStarted,
                SideChatEvent::ToolUsed("Read".into()),
                SideChatEvent::Text("Teal".into()),
                SideChatEvent::Answered { error: None },
                SideChatEvent::Answered {
                    error: Some("Claude could not answer".into())
                },
            ]
        );
    }
}
