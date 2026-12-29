use agent_client_protocol::{v1::schema as acp_v1, v2::schema as acp_v2};
use anyhow::{Result, bail};

pub fn from_v1(notice: acp_v1::Notice) -> Result<acp_v2::Notice> {
    let severity = match notice.severity {
        acp_v1::NoticeSeverity::Info => acp_v2::NoticeSeverity::Info,
        acp_v1::NoticeSeverity::Warning => acp_v2::NoticeSeverity::Warning,
        acp_v1::NoticeSeverity::Error => acp_v2::NoticeSeverity::Error,
        acp_v1::NoticeSeverity::Other(severity) => acp_v2::NoticeSeverity::Other(severity),
        _ => bail!("Unsupported legacy notice severity"),
    };
    Ok(acp_v2::Notice::new(severity, notice.title)
        .description(notice.description)
        .meta(notice.meta))
}

/// Whether this is a message a plugin printed from a `SessionStart` hook.
///
/// Claude Code reports hook output as plain text, so its "SessionStart:compact says: " prefix is
/// the only thing that identifies it. The agent moves a long first line into the description under
/// a generic title, so the prefix can be in either field.
pub(crate) fn is_startup_hook_message(notice: &acp_v2::Notice) -> bool {
    matches!(notice.severity, acp_v2::NoticeSeverity::Info)
        && (has_startup_hook_prefix(&notice.title)
            || notice
                .description
                .as_deref()
                .is_some_and(has_startup_hook_prefix))
}

fn has_startup_hook_prefix(text: &str) -> bool {
    text.lines()
        .next()
        .and_then(|line| line.strip_prefix("SessionStart"))
        .and_then(|rest| rest.split_once(" says:"))
        .is_some_and(|(source, _)| {
            source.is_empty()
                || source
                    .strip_prefix(':')
                    .is_some_and(|source| !source.contains(char::is_whitespace))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_informational_startup_hook_messages_are_recognized() {
        use acp_v2::NoticeSeverity::{Error, Info, Warning};

        for (severity, title, description, expected) in [
            (
                Info,
                "SessionStart:compact says: Cloud Sync: off",
                None,
                true,
            ),
            (Info, "SessionStart:startup says:", Some("Banner"), true),
            (Info, "SessionStart says: Welcome", None, true),
            (
                Info,
                "Claude reported a notice",
                Some("SessionStart:resume says: A long first line"),
                true,
            ),
            (Warning, "SessionStart:startup says: Failed", None, false),
            (Error, "SessionStart:startup says: Failed", None, false),
            (Info, "Stop says: Tests must pass first", None, false),
            (Info, "SessionStart:startup hook error", None, false),
            (Info, "SessionStarted says: hello", None, false),
            (
                Info,
                "Stop says: Blocked",
                Some("Details\nSessionStart:startup says: quoted"),
                false,
            ),
        ] {
            let notice =
                acp_v2::Notice::new(severity, title).description(description.map(str::to_string));
            assert_eq!(is_startup_hook_message(&notice), expected, "{notice:?}");
        }
    }

    #[test]
    fn legacy_notices_preserve_fields_and_unknown_severities() -> Result<()> {
        for (legacy, expected) in [
            (
                acp_v1::Notice::new(acp_v1::NoticeSeverity::Info, "Using default configuration"),
                json!({"severity": "info", "title": "Using default configuration"}),
            ),
            (
                serde_json::from_value(json!({
                    "severity": "warning",
                    "title": "MCP server unavailable",
                    "description": null,
                    "_meta": null
                }))?,
                json!({"severity": "warning", "title": "MCP server unavailable"}),
            ),
            (
                acp_v1::Notice::new(acp_v1::NoticeSeverity::Error, "Optional integration failed")
                    .description("")
                    .meta(acp_v1::Meta::new()),
                json!({
                    "severity": "error",
                    "title": "Optional integration failed",
                    "description": "",
                    "_meta": {}
                }),
            ),
            (
                acp_v1::Notice::new(
                    acp_v1::NoticeSeverity::Other("critical".into()),
                    "Future severity",
                )
                .description("**Plain text**, not Markdown.\nWork continues.")
                .meta(acp_v1::Meta::from_iter([(
                    "extension".into(),
                    json!({"nested": [null, true, {"value": "retained"}]}),
                )])),
                json!({
                    "severity": "critical",
                    "title": "Future severity",
                    "description": "**Plain text**, not Markdown.\nWork continues.",
                    "_meta": {"extension": {"nested": [null, true, {"value": "retained"}]}}
                }),
            ),
            (
                acp_v1::Notice::new(
                    acp_v1::NoticeSeverity::Other("_custom/β".into()),
                    "Custom severity",
                ),
                json!({"severity": "_custom/β", "title": "Custom severity"}),
            ),
        ] {
            assert_eq!(serde_json::to_value(from_v1(legacy)?)?, expected);
        }
        Ok(())
    }
}
