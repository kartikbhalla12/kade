//! Converts between Markdown and the Atlassian Document Format, which Jira
//! stores descriptions and comments in.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd};
use serde_json::{Map, Value, json};
use std::ops::Range;

/// Links with this scheme are mentions of the account that follows it.
pub const MENTION_SCHEME: &str = "accountid:";

#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    pub markdown: String,
    /// Whether [`to_document`] gives back the same document. When it doesn't,
    /// saving an edit would lose something.
    pub can_edit: bool,
    /// The images and videos between the blocks, in order. Those inside of lists,
    /// tables and quotes are left out.
    pub media: Vec<Media>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Media {
    /// The text in the Markdown that stands for it.
    pub range: Range<usize>,
    pub file_name: String,
    /// In pixels.
    pub size: Option<(f32, f32)>,
}

impl Media {
    fn from_node(node: &Value, text: &str) -> Option<Self> {
        let attributes = &node["attrs"];
        // External media are not among the attachments.
        let file_name = attributes["alt"]
            .as_str()
            .filter(|_| attributes["type"] != "external")?;
        let length = |name: &str| {
            attributes[name]
                .as_f64()
                .map(|length| length as f32)
                .filter(|length| length.is_finite() && *length >= 1.)
        };
        Some(Self {
            range: 0..text.len(),
            file_name: file_name.to_string(),
            size: length("width").zip(length("height")),
        })
    }

    fn shifted(mut self, by: usize) -> Self {
        self.range = self.range.start + by..self.range.end + by;
        self
    }
}

pub fn to_markdown(document: &Value) -> Document {
    let document = normalized(document);
    let (markdown, media) = write_blocks_with_media(children(&document));
    let can_edit = normalized(&to_document(&markdown)) == document;
    Document {
        markdown,
        can_edit,
        media,
    }
}

pub fn to_document(markdown: &str) -> Value {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut reader = Reader {
        events: merge_text(Parser::new_ext(markdown, options).into_offset_iter()).into_iter(),
        next_task_id: 1,
    };
    let content = reader.blocks(None);
    json!({ "type": "doc", "version": 1, "content": content })
}

fn kind(node: &Value) -> &str {
    node["type"].as_str().unwrap_or_default()
}

fn children(node: &Value) -> &[Value] {
    node["content"].as_array().map_or(&[], Vec::as_slice)
}

fn node(kind: &str, content: Vec<Value>) -> Value {
    json!({ "type": kind, "content": content })
}

fn plain_text(text: impl Into<String>) -> Value {
    json!({ "type": "text", "text": text.into() })
}

fn is_text(node: &Value) -> bool {
    kind(node) == "text"
}

fn text_of(node: &Value) -> &str {
    node["text"].as_str().unwrap_or_default()
}

fn marks(node: &Value) -> &[Value] {
    node["marks"].as_array().map_or(&[], Vec::as_slice)
}

fn has_mark(node: &Value, name: &str) -> bool {
    marks(node).iter().any(|mark| kind(mark) == name)
}

fn marked_text(text: &str, marks: &[Value]) -> Value {
    if marks.is_empty() {
        plain_text(text)
    } else {
        json!({ "type": "text", "text": text, "marks": marks })
    }
}

// Normalizing

/// Removes what makes no difference to a reader, so that documents can be
/// compared, and so that Markdown has a way to write what is left.
fn normalized(node: &Value) -> Value {
    let node_kind = kind(node);
    let mut result = Map::new();
    result.insert("type".into(), node_kind.into());
    if let Some(attributes) = node["attrs"].as_object() {
        let attributes: Map<String, Value> = attributes
            .iter()
            .filter(|(name, value)| !is_default_attribute(node_kind, name, value))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        if !attributes.is_empty() {
            result.insert("attrs".into(), attributes.into());
        }
    }
    // Marks on whole blocks, such as an indentation, can't be written.
    if !marks(node).is_empty() {
        result.insert("marks".into(), node["marks"].clone());
    }
    if let Some(text) = node["text"].as_str() {
        result.insert("text".into(), text.into());
    }
    if let Some(content) = node["content"].as_array() {
        let is_code = node_kind == "codeBlock";
        let has_inline_content = content.iter().any(is_inline);
        let content = if is_code {
            let text: String = content.iter().map(text_of).collect();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![plain_text(text)]
            }
        } else if has_inline_content {
            normalized_inline(content)
        } else {
            content
                .iter()
                .map(normalized)
                .filter(|child| kind(child) != "paragraph" || !children(child).is_empty())
                .collect()
        };
        if !content.is_empty() {
            result.insert("content".into(), content.into());
        }
    }
    result.into()
}

fn is_default_attribute(kind: &str, name: &str, value: &Value) -> bool {
    match (kind, name) {
        (_, "localId") => true,
        ("orderedList", "order") => value.as_u64() == Some(1),
        ("table", "isNumberColumnEnabled") => value.as_bool() == Some(false),
        ("table", "layout") => matches!(value.as_str(), Some("default" | "center" | "align-start")),
        ("tableCell" | "tableHeader", "colspan" | "rowspan") => value.as_u64() == Some(1),
        ("mention", "accessLevel" | "userType") => true,
        _ => value.is_null() || value.as_str() == Some(""),
    }
}

fn is_inline(node: &Value) -> bool {
    matches!(
        kind(node),
        "text"
            | "hardBreak"
            | "mention"
            | "emoji"
            | "inlineCard"
            | "date"
            | "status"
            | "mediaInline"
    )
}

fn normalized_inline(content: &[Value]) -> Vec<Value> {
    let mut nodes = Vec::new();
    for child in content {
        if is_text(child) {
            push_text(&mut nodes, text_of(child), &normalized_marks(child));
        } else {
            nodes.push(normalized(child));
        }
    }

    let mut linked = Vec::new();
    for child in nodes {
        if is_text(&child) && !has_mark(&child, "link") && !has_mark(&child, "code") {
            let text = text_of(&child);
            let mut written = 0;
            for url in bare_urls(text) {
                push_text(&mut linked, &text[written..url.start], marks(&child));
                let address = &text[url.clone()];
                let mut link_marks = marks(&child).to_vec();
                link_marks.push(link_mark(address));
                sort_marks(&mut link_marks);
                push_text(&mut linked, address, &link_marks);
                written = url.end;
            }
            push_text(&mut linked, &text[written..], marks(&child));
        } else {
            linked.push(child);
        }
    }

    // Markdown can't have emphasis that starts or ends with a space, and a
    // reader can't see it.
    let mut spaced = Vec::new();
    for child in linked {
        if !is_text(&child) || marks(&child).is_empty() || has_mark(&child, "code") {
            if is_text(&child) {
                push_text(&mut spaced, text_of(&child), marks(&child));
            } else {
                spaced.push(child);
            }
            continue;
        }
        let text = text_of(&child);
        let without_start = text.trim_start();
        let start = text.len() - without_start.len();
        let end = start + without_start.trim_end().len();
        push_text(&mut spaced, &text[..start], &[]);
        push_text(&mut spaced, &text[start..end], marks(&child));
        push_text(&mut spaced, &text[end..], &[]);
    }

    trim_lines(spaced)
}

/// Drops spaces around line breaks, and line breaks at both ends.
fn trim_lines(content: Vec<Value>) -> Vec<Value> {
    let mut trimmed: Vec<Value> = Vec::new();
    for child in content {
        let is_line_start = trimmed.last().is_none_or(|last| kind(last) == "hardBreak");
        if is_text(&child) && !has_mark(&child, "code") {
            let text = text_of(&child);
            let text = if is_line_start {
                text.trim_start_matches(is_blank)
            } else {
                text
            };
            push_text(&mut trimmed, text, marks(&child));
        } else {
            if kind(&child) == "hardBreak" {
                trim_end(&mut trimmed);
                if trimmed.is_empty() {
                    continue;
                }
            }
            trimmed.push(child);
        }
    }
    loop {
        trim_end(&mut trimmed);
        if trimmed.last().is_none_or(|last| kind(last) != "hardBreak") {
            break;
        }
        trimmed.pop();
    }
    trimmed
}

fn trim_end(content: &mut Vec<Value>) {
    while let Some(last) = content.last()
        && is_text(last)
        && !has_mark(last, "code")
    {
        let text = text_of(last);
        let trimmed = text.trim_end_matches(is_blank);
        if trimmed.len() == text.len() {
            break;
        }
        let trimmed = marked_text(trimmed, marks(last));
        content.pop();
        if !text_of(&trimmed).is_empty() {
            content.push(trimmed);
        }
    }
}

/// Jira's editor leaves zero-width characters behind on empty lines.
fn is_blank(character: char) -> bool {
    character.is_whitespace() || matches!(character, '\u{200b}'..='\u{200d}' | '\u{feff}')
}

fn normalized_marks(node: &Value) -> Vec<Value> {
    let mut marks: Vec<Value> = marks(node)
        .iter()
        .map(|mark| match (kind(mark), mark["attrs"]["href"].as_str()) {
            ("link", Some(href)) if mark["attrs"]["title"].as_str().is_none_or(str::is_empty) => {
                link_mark(href)
            }
            _ => mark.clone(),
        })
        .collect();
    sort_marks(&mut marks);
    marks.dedup();
    marks
}

fn sort_marks(marks: &mut [Value]) {
    marks.sort_by_key(|mark| kind(mark).to_string());
}

fn link_mark(href: &str) -> Value {
    json!({ "type": "link", "attrs": { "href": href } })
}

fn push_text(content: &mut Vec<Value>, text: &str, text_marks: &[Value]) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = content.last_mut()
        && is_text(last)
        && marks(last) == text_marks
    {
        let joined = format!("{}{text}", text_of(last));
        *last = marked_text(&joined, text_marks);
    } else {
        content.push(marked_text(text, text_marks));
    }
}

fn bare_urls(text: &str) -> Vec<Range<usize>> {
    let mut urls: Vec<Range<usize>> = Vec::new();
    for scheme in ["https://", "http://"] {
        for (start, _) in text.match_indices(scheme) {
            let starts_word = text[..start]
                .chars()
                .next_back()
                .is_none_or(|before| before.is_whitespace() || matches!(before, '(' | '"' | '\''));
            if !starts_word {
                continue;
            }
            let rest = &text[start..];
            let length = rest
                .find(|character: char| {
                    character.is_whitespace() || matches!(character, '<' | '>' | '"' | '`')
                })
                .unwrap_or(rest.len());
            let url = rest[..length]
                .trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '*', '_', '~', '\'']);
            if url.len() > scheme.len() {
                urls.push(start..start + url.len());
            }
        }
    }
    urls.sort_by_key(|url| url.start);
    urls.dedup_by(|next, previous| next.start < previous.end);
    urls
}

// Writing Markdown

fn write_blocks(blocks: &[Value]) -> String {
    write_blocks_with_media(blocks).0
}

fn write_blocks_with_media(blocks: &[Value]) -> (String, Vec<Media>) {
    let mut markdown = String::new();
    let mut media = Vec::new();
    let mut previous_list: Option<(&str, bool)> = None;
    for block in blocks {
        // Markdown joins lists that follow each other unless their bullets differ.
        let use_other_bullet = previous_list
            .is_some_and(|(previous, used_other)| previous == list_family(block) && !used_other);
        let (text, block_media) = write_block_with_media(block, use_other_bullet);
        previous_list =
            (!list_family(block).is_empty()).then(|| (list_family(block), use_other_bullet));
        if text.is_empty() {
            continue;
        }
        if !markdown.is_empty() {
            markdown.push_str("\n\n");
        }
        media.extend(
            block_media
                .into_iter()
                .map(|media| media.shifted(markdown.len())),
        );
        markdown.push_str(&text);
    }
    (markdown, media)
}

fn list_family(block: &Value) -> &'static str {
    match kind(block) {
        "bulletList" | "taskList" | "decisionList" => "bullet",
        "orderedList" => "ordered",
        _ => "",
    }
}

/// Only finds media where the Markdown can be split without breaking a block.
fn write_block_with_media(block: &Value, use_other_bullet: bool) -> (String, Vec<Media>) {
    match kind(block) {
        "media" => {
            let text = write_block(block, use_other_bullet);
            let media = Media::from_node(block, &text).into_iter().collect();
            (text, media)
        }
        "mediaSingle" | "mediaGroup" => write_blocks_with_media(children(block)),
        "expand" | "nestedExpand" => {
            let title = block["attrs"]["title"].as_str().unwrap_or_default();
            let (body, media) = write_blocks_with_media(children(block));
            if title.is_empty() {
                return (body, media);
            }
            let title = format!("**{}**\n\n", escaped(title, true, false));
            let media = media
                .into_iter()
                .map(|media| media.shifted(title.len()))
                .collect();
            (title + &body, media)
        }
        _ => (write_block(block, use_other_bullet), Vec::new()),
    }
}

fn write_block(block: &Value, use_other_bullet: bool) -> String {
    let content = children(block);
    match kind(block) {
        "paragraph" => write_inline(content, false),
        "heading" => {
            let level = block["attrs"]["level"].as_u64().unwrap_or(1).clamp(1, 6) as usize;
            format!(
                "{} {}",
                "#".repeat(level),
                write_inline(content, false).replace('\n', " ")
            )
        }
        "bulletList" | "decisionList" => {
            let bullet = if use_other_bullet { "* " } else { "- " };
            let items: Vec<_> = content
                .iter()
                .map(|item| indent(bullet, &write_item(item)))
                .collect();
            items.join("\n")
        }
        "orderedList" => {
            let first = block["attrs"]["order"].as_u64().unwrap_or(1);
            let delimiter = if use_other_bullet { ')' } else { '.' };
            let items: Vec<_> = content
                .iter()
                .zip(first..)
                .map(|(item, number)| indent(&format!("{number}{delimiter} "), &write_item(item)))
                .collect();
            items.join("\n")
        }
        "taskList" => {
            let bullet = if use_other_bullet { "*" } else { "-" };
            let items: Vec<_> = content
                .iter()
                .map(|item| {
                    if kind(item) == "taskList" {
                        indent("  ", &write_block(item, false))
                    } else {
                        let mark = if item["attrs"]["state"] == "DONE" {
                            'x'
                        } else {
                            ' '
                        };
                        let text = write_inline(children(item), false);
                        indent("  ", &format!("{bullet} [{mark}] {text}"))
                            .trim_start()
                            .to_string()
                    }
                })
                .collect();
            items.join("\n")
        }
        "blockquote" | "panel" => write_blocks(content)
            .split('\n')
            .map(|line| format!("> {line}").trim_end().to_string())
            .collect::<Vec<_>>()
            .join("\n"),
        "codeBlock" => {
            let code: String = content.iter().map(text_of).collect();
            let mut fence = "```".to_string();
            while code.contains(&fence) {
                fence.push('`');
            }
            let language = block["attrs"]["language"].as_str().unwrap_or_default();
            format!("{fence}{language}\n{code}\n{fence}")
        }
        "rule" => "---".to_string(),
        "table" => write_table(content),
        "expand" | "nestedExpand" => write_block_with_media(block, use_other_bullet).0,
        "media" => {
            let name = block["attrs"]["alt"]
                .as_str()
                .filter(|name| !name.is_empty())
                .unwrap_or("see the attachments");
            format!("*Attachment: {}*", escaped(name, false, false))
        }
        "blockCard" | "embedCard" => write_card(block),
        _ if content.iter().any(is_inline) => write_inline(content, false),
        _ => write_blocks(content),
    }
}

fn write_item(item: &Value) -> String {
    let content = children(item);
    if content.iter().any(is_inline) {
        return write_inline(content, false);
    }
    let mut markdown = String::new();
    for block in content {
        let text = write_block(block, false);
        if !markdown.is_empty() {
            // Only a list that starts at 1 can directly follow text.
            let can_follow_text =
                !list_family(block).is_empty() && block["attrs"]["order"].is_null();
            markdown.push_str(if can_follow_text { "\n" } else { "\n\n" });
        }
        markdown.push_str(&text);
    }
    markdown
}

fn indent(marker: &str, text: &str) -> String {
    let indentation = " ".repeat(marker.len());
    let mut result = marker.to_string();
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            result.push('\n');
            if !line.is_empty() {
                result.push_str(&indentation);
            }
        }
        result.push_str(line);
    }
    result
}

fn write_table(rows: &[Value]) -> String {
    let mut lines = Vec::new();
    let columns = rows
        .iter()
        .map(|row| children(row).len())
        .max()
        .unwrap_or_default();
    let has_header = rows
        .first()
        .is_some_and(|row| children(row).iter().all(|cell| kind(cell) == "tableHeader"));
    let separator = format!("|{}", " --- |".repeat(columns));
    if !has_header {
        lines.push(format!("|{}", "  |".repeat(columns)));
        lines.push(separator.clone());
    }
    for (index, row) in rows.iter().enumerate() {
        let mut line = "|".to_string();
        for cell in children(row) {
            let text = children(cell)
                .iter()
                .map(|block| {
                    if kind(block) == "paragraph" {
                        write_inline(children(block), true)
                    } else {
                        write_block(block, false).replace('|', "\\|")
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
                .replace('\n', " ");
            line.push_str(&format!(" {text} |"));
        }
        lines.push(line);
        if index == 0 && has_header {
            lines.push(separator.clone());
        }
    }
    lines.join("\n")
}

fn write_card(card: &Value) -> String {
    match card["attrs"]["url"].as_str() {
        Some(url) => format!("<{url}>"),
        None => String::new(),
    }
}

fn write_inline(content: &[Value], is_in_table: bool) -> String {
    let mut markdown = String::new();
    // The marks that are open, outermost first.
    let mut open: Vec<Value> = Vec::new();
    for (index, child) in content.iter().enumerate() {
        let wanted: Vec<Value> = marks(child)
            .iter()
            .filter(|mark| matches!(kind(mark), "strong" | "em" | "strike" | "link"))
            .cloned()
            .collect();
        let kept = open.iter().take_while(|mark| wanted.contains(mark)).count();
        close_marks(&mut markdown, &mut open, kept);

        match kind(child) {
            "text" => {
                let text = text_of(child);
                let link = wanted
                    .iter()
                    .find(|mark| kind(mark) == "link")
                    .and_then(|mark| mark["attrs"]["href"].as_str());
                let is_followed_by_space = content.get(index + 1).is_none_or(|next| {
                    kind(next) == "hardBreak"
                        || is_text(next)
                            && marks(next).is_empty()
                            && text_of(next).starts_with(char::is_whitespace)
                });
                let is_bare_url = link == Some(text)
                    && !open.iter().any(|mark| kind(mark) == "link")
                    && wanted.len() == 1
                    && is_followed_by_space
                    && markdown
                        .chars()
                        .next_back()
                        .is_none_or(|last| last.is_whitespace() || last == '(')
                    && bare_urls(text).first() == Some(&(0..text.len()));
                if is_bare_url {
                    markdown.push_str(text);
                    continue;
                }
                let mut new_marks: Vec<Value> = wanted
                    .into_iter()
                    .filter(|mark| !open.contains(mark))
                    .collect();
                // A mark that lasts longer has to be opened first.
                new_marks.sort_by_key(|mark| {
                    std::cmp::Reverse(
                        content
                            .iter()
                            .skip(index)
                            .take_while(|next| marks(next).contains(mark))
                            .count(),
                    )
                });
                for mark in new_marks {
                    markdown.push_str(match kind(&mark) {
                        "strong" => "**",
                        "em" => "*",
                        "strike" => "~~",
                        _ => "[",
                    });
                    open.push(mark);
                }
                if has_mark(child, "code") {
                    markdown.push_str(&code_span(text, is_in_table));
                } else {
                    let is_line_start = markdown.is_empty() || markdown.ends_with('\n');
                    markdown.push_str(&escaped(text, is_line_start, is_in_table));
                }
            }
            "hardBreak" => {
                // An empty line would start another paragraph.
                if markdown.ends_with('\n') {
                    markdown.push('\\');
                }
                markdown.push('\n');
            }
            "mention" => {
                let name = child["attrs"]["text"].as_str().unwrap_or("someone");
                let id = child["attrs"]["id"].as_str().unwrap_or_default();
                markdown.push_str(&format!(
                    "[@{}]({MENTION_SCHEME}{id})",
                    escaped(name.trim_start_matches('@'), false, is_in_table)
                ));
            }
            "inlineCard" => markdown.push_str(&write_card(child)),
            "emoji" => markdown.push_str(
                child["attrs"]["text"]
                    .as_str()
                    .or_else(|| child["attrs"]["shortName"].as_str())
                    .unwrap_or_default(),
            ),
            "status" => {
                let text = child["attrs"]["text"].as_str().unwrap_or_default();
                markdown.push_str(&code_span(text, is_in_table));
            }
            "date" => markdown.push_str(&date_text(&child["attrs"]["timestamp"])),
            _ => {
                let name = child["attrs"]["alt"].as_str().unwrap_or("attachment");
                markdown.push_str(&escaped(name, false, is_in_table));
            }
        }
    }
    close_marks(&mut markdown, &mut open, 0);
    markdown
}

fn close_marks(markdown: &mut String, open: &mut Vec<Value>, keep: usize) {
    while open.len() > keep {
        let Some(mark) = open.pop() else {
            break;
        };
        match kind(&mark) {
            "strong" => markdown.push_str("**"),
            "em" => markdown.push('*'),
            "strike" => markdown.push_str("~~"),
            _ => {
                let href = mark["attrs"]["href"].as_str().unwrap_or_default();
                if href.contains([' ', '(', ')', '<', '>']) {
                    let href = href.replace('<', "%3C").replace('>', "%3E");
                    markdown.push_str(&format!("](<{href}>)"));
                } else {
                    markdown.push_str(&format!("]({href})"));
                }
            }
        }
    }
}

fn date_text(timestamp: &Value) -> String {
    timestamp
        .as_str()
        .and_then(|text| text.parse::<i64>().ok())
        .or_else(|| timestamp.as_i64())
        .and_then(|milliseconds| {
            time::OffsetDateTime::from_unix_timestamp(milliseconds / 1000).ok()
        })
        .map(|time| time.date().to_string())
        .unwrap_or_default()
}

fn code_span(text: &str, is_in_table: bool) -> String {
    let text = if is_in_table {
        text.replace('|', "\\|")
    } else {
        text.to_string()
    };
    let mut fence = "`".to_string();
    while text.contains(&fence) {
        fence.push('`');
    }
    let needs_space = text.starts_with('`')
        || text.ends_with('`')
        || text.starts_with(' ') && text.ends_with(' ') && !text.trim().is_empty();
    let space = if needs_space { " " } else { "" };
    format!("{fence}{space}{text}{space}{fence}")
}

/// Only escapes what would otherwise be read as Markdown, because people see
/// this text when they edit it.
fn escaped(text: &str, is_line_start: bool, is_in_table: bool) -> String {
    let mut result = String::with_capacity(text.len());
    if is_line_start && needs_line_start_escape(text) {
        let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        result.push_str(&text[..digits]);
        result.push('\\');
        push_escaped(&mut result, text, digits, is_in_table);
    } else {
        push_escaped(&mut result, text, 0, is_in_table);
    }
    result
}

fn push_escaped(result: &mut String, text: &str, from: usize, is_in_table: bool) {
    let is_forced = result.ends_with('\\');
    for (index, character) in text.char_indices().skip_while(|(index, _)| *index < from) {
        if index == from && is_forced {
            result.push(character);
            continue;
        }
        let before = text[..index].chars().next_back();
        let after = text[index + character.len_utf8()..].chars().next();
        let is_word = |character: Option<char>| character.is_some_and(char::is_alphanumeric);
        let is_space = |character: Option<char>| character.is_none_or(char::is_whitespace);
        let needs_escape = match character {
            '`' => true,
            '*' => !(is_space(before) && is_space(after) && before.is_some() && after.is_some()),
            '_' => !(is_word(before) && is_word(after)),
            '~' => before == Some('~') || after == Some('~'),
            '\\' => after.is_none_or(|after| after.is_ascii_punctuation()),
            '<' => after.is_some_and(|after| {
                after.is_ascii_alphabetic() || matches!(after, '/' | '!' | '?')
            }),
            '&' => after.is_some_and(|after| after == '#' || after.is_ascii_alphabetic()),
            '[' | ']' => text.contains("](") || text.contains("]:") || text.contains("]["),
            '|' => is_in_table,
            _ => false,
        };
        if needs_escape {
            result.push('\\');
        }
        result.push(character);
    }
}

fn needs_line_start_escape(text: &str) -> bool {
    let is_end = |rest: &str| rest.is_empty() || rest.starts_with(char::is_whitespace);
    if let Some(rest) = text.strip_prefix(['-', '+']) {
        return is_end(rest) || rest.trim_matches(['-', ' ']).is_empty();
    }
    if text.starts_with('>') || text.starts_with('=') || text.starts_with('|') {
        return true;
    }
    if text.starts_with('#') {
        return is_end(text.trim_start_matches('#'));
    }
    let rest = text.trim_start_matches(|character: char| character.is_ascii_digit());
    rest.len() < text.len() && rest.strip_prefix(['.', ')']).is_some_and(is_end)
}

// Reading Markdown

type Events<'a> = std::vec::IntoIter<Event<'a>>;

/// The parser splits text wherever Markdown could have started, which would hide
/// links that are written without brackets.
fn merge_text<'a>(events: impl Iterator<Item = (Event<'a>, Range<usize>)>) -> Vec<Event<'a>> {
    let mut merged: Vec<Event<'a>> = Vec::new();
    for (event, _) in events {
        if let (Some(Event::Text(previous)), Event::Text(text)) = (merged.last_mut(), &event) {
            *previous = format!("{previous}{text}").into();
        } else {
            merged.push(event);
        }
    }
    merged
}

struct Reader<'a> {
    events: Events<'a>,
    next_task_id: usize,
}

impl<'a> Reader<'a> {
    /// Reads up to the end of the block that contains these.
    fn blocks(&mut self, end: Option<TagEnd>) -> Vec<Value> {
        let mut blocks: Vec<Value> = Vec::new();
        // Tight list items have text without a paragraph around it.
        let mut loose_text: Vec<Value> = Vec::new();
        while let Some(event) = self.events.next() {
            let block = match event {
                Event::End(tag) if Some(tag) == end => break,
                Event::Start(tag) => match self.block(tag) {
                    Ok(block) => block,
                    Err(tag) => {
                        self.inline_tag(tag, &mut loose_text, &[]);
                        continue;
                    }
                },
                Event::Rule => vec![json!({ "type": "rule" })],
                event => {
                    push_inline_event(event, &mut loose_text, &[]);
                    continue;
                }
            };
            flush_paragraph(&mut blocks, &mut loose_text);
            blocks.extend(block);
        }
        flush_paragraph(&mut blocks, &mut loose_text);
        blocks
    }

    fn block(&mut self, tag: Tag<'a>) -> Result<Vec<Value>, Tag<'a>> {
        let block = match tag {
            Tag::Paragraph => node("paragraph", self.inline(TagEnd::Paragraph)),
            Tag::Heading { level, .. } => {
                let mut heading = node("heading", self.inline(TagEnd::Heading(level)));
                heading["attrs"] = json!({ "level": heading_level(level) });
                heading
            }
            Tag::BlockQuote(kind) => {
                let content = self.blocks(Some(TagEnd::BlockQuote(kind)));
                node("blockquote", simplified(content))
            }
            Tag::CodeBlock(kind) => {
                let mut code = String::new();
                for event in self.events.by_ref() {
                    match event {
                        Event::End(TagEnd::CodeBlock) => break,
                        Event::Text(text) => code.push_str(&text),
                        _ => {}
                    }
                }
                let code = code.strip_suffix('\n').unwrap_or(&code);
                let content = if code.is_empty() {
                    Vec::new()
                } else {
                    vec![plain_text(code)]
                };
                let mut block = node("codeBlock", content);
                if let CodeBlockKind::Fenced(language) = kind
                    && !language.is_empty()
                {
                    block["attrs"] = json!({ "language": language.as_ref() });
                }
                block
            }
            Tag::HtmlBlock => {
                let mut content = Vec::new();
                for event in self.events.by_ref() {
                    match event {
                        Event::End(TagEnd::HtmlBlock) => break,
                        Event::Html(html) | Event::Text(html) => {
                            for (index, line) in html.trim_end_matches('\n').split('\n').enumerate()
                            {
                                if index > 0 || !content.is_empty() {
                                    content.push(json!({ "type": "hardBreak" }));
                                }
                                push_text(&mut content, line, &[]);
                            }
                        }
                        _ => {}
                    }
                }
                node("paragraph", content)
            }
            Tag::List(first) => return Ok(self.list(first)),
            Tag::Table(_) => self.table(),
            tag => return Err(tag),
        };
        Ok(vec![block])
    }

    fn list(&mut self, first: Option<u64>) -> Vec<Value> {
        // Each item with its task mark, if it has one.
        let mut items: Vec<(Option<bool>, Vec<Value>)> = Vec::new();
        while let Some(event) = self.events.next() {
            match event {
                Event::End(TagEnd::List(_)) => break,
                Event::Start(Tag::Item) => {
                    let mut content = self.blocks(Some(TagEnd::Item));
                    let is_done = take_task_mark(&mut content);
                    items.push((is_done, content));
                }
                _ => {}
            }
        }

        let is_task_list = first.is_none()
            && !items.is_empty()
            && items.iter().all(|(is_done, content)| {
                is_done.is_some()
                    && content.iter().enumerate().all(|(index, block)| {
                        kind(block) == "taskList" || index == 0 && kind(block) == "paragraph"
                    })
            });
        if is_task_list {
            let mut content = Vec::new();
            for (is_done, blocks) in items {
                let mut blocks = blocks.into_iter().peekable();
                let text = blocks
                    .next_if(|block| kind(block) == "paragraph")
                    .map(|paragraph| children(&paragraph).to_vec())
                    .unwrap_or_default();
                let state = if is_done == Some(true) {
                    "DONE"
                } else {
                    "TODO"
                };
                let mut item = node("taskItem", text);
                item["attrs"] = json!({ "localId": self.task_id(), "state": state });
                content.push(item);
                content.extend(blocks);
            }
            let mut list = node("taskList", content);
            list["attrs"] = json!({ "localId": self.task_id() });
            return vec![list];
        }

        let content = items
            .into_iter()
            .map(|(is_done, content)| {
                let mut content = simplified(content);
                if let Some(is_done) = is_done {
                    let mark = plain_text(if is_done { "[x] " } else { "[ ] " });
                    match content.first_mut() {
                        Some(first) if kind(first) == "paragraph" => {
                            let mut text = vec![mark];
                            text.extend(children(first).iter().cloned());
                            *first = node("paragraph", text);
                        }
                        _ => content.insert(0, node("paragraph", vec![mark])),
                    }
                }
                // Jira doesn't accept an item that starts with a list.
                if content
                    .first()
                    .is_none_or(|first| !matches!(kind(first), "paragraph" | "codeBlock"))
                {
                    content.insert(0, node("paragraph", Vec::new()));
                }
                node("listItem", content)
            })
            .collect();
        match first {
            Some(first) => {
                let mut list = node("orderedList", content);
                if first != 1 {
                    list["attrs"] = json!({ "order": first });
                }
                vec![list]
            }
            None => vec![node("bulletList", content)],
        }
    }

    fn task_id(&mut self) -> String {
        let id = self.next_task_id;
        self.next_task_id += 1;
        id.to_string()
    }

    fn table(&mut self) -> Value {
        let mut rows = Vec::new();
        let mut cells = Vec::new();
        let mut is_header = false;
        while let Some(event) = self.events.next() {
            match event {
                Event::Start(Tag::TableHead) => is_header = true,
                Event::Start(Tag::TableCell) => {
                    let text = self.inline(TagEnd::TableCell);
                    let kind = if is_header {
                        "tableHeader"
                    } else {
                        "tableCell"
                    };
                    cells.push(node(kind, vec![node("paragraph", text)]));
                }
                Event::End(TagEnd::TableHead | TagEnd::TableRow) => {
                    is_header = false;
                    rows.push(node("tableRow", std::mem::take(&mut cells)));
                }
                Event::End(TagEnd::Table) => break,
                _ => {}
            }
        }
        node("table", rows)
    }

    fn inline(&mut self, end: TagEnd) -> Vec<Value> {
        let mut content = Vec::new();
        self.inline_until(end, &mut content, &[]);
        content
    }

    fn inline_until(&mut self, end: TagEnd, content: &mut Vec<Value>, marks: &[Value]) {
        while let Some(event) = self.events.next() {
            match event {
                Event::End(tag) if tag == end => break,
                Event::Start(tag) => self.inline_tag(tag, content, marks),
                event => push_inline_event(event, content, marks),
            }
        }
    }

    fn inline_tag(&mut self, tag: Tag<'a>, content: &mut Vec<Value>, marks: &[Value]) {
        let end = tag.to_end();
        let mark = match &tag {
            Tag::Strong => json!({ "type": "strong" }),
            Tag::Emphasis => json!({ "type": "em" }),
            Tag::Strikethrough => json!({ "type": "strike" }),
            Tag::Link {
                link_type: LinkType::Autolink,
                dest_url,
                ..
            } => {
                self.inline_until(end, &mut Vec::new(), &[]);
                content
                    .push(json!({ "type": "inlineCard", "attrs": { "url": dest_url.as_ref() } }));
                return;
            }
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                if let Some(id) = dest_url.strip_prefix(MENTION_SCHEME) {
                    let mut name = Vec::new();
                    self.inline_until(end, &mut name, &[]);
                    let name: String = name.iter().map(text_of).collect();
                    content.push(json!({ "type": "mention", "attrs": { "id": id, "text": name } }));
                    return;
                }
                link_mark(dest_url)
            }
            _ => {
                self.inline_until(end, content, marks);
                return;
            }
        };
        let mut marks = marks.to_vec();
        if !marks.contains(&mark) {
            marks.push(mark);
        }
        sort_marks(&mut marks);
        self.inline_until(end, content, &marks);
    }
}

fn push_inline_event(event: Event, content: &mut Vec<Value>, marks: &[Value]) {
    match event {
        Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
            let is_linked = marks.iter().any(|mark| kind(mark) == "link");
            let mut written = 0;
            for url in bare_urls(&text).into_iter().filter(|_| !is_linked) {
                push_text(content, &text[written..url.start], marks);
                let address = &text[url.clone()];
                let mut link_marks = marks.to_vec();
                link_marks.push(link_mark(address));
                sort_marks(&mut link_marks);
                push_text(content, address, &link_marks);
                written = url.end;
            }
            push_text(content, &text[written..], marks);
        }
        Event::Code(code) => {
            // Jira only accepts a link together with code.
            let mut code_marks: Vec<Value> = marks
                .iter()
                .filter(|mark| kind(mark) == "link")
                .cloned()
                .collect();
            code_marks.push(json!({ "type": "code" }));
            sort_marks(&mut code_marks);
            push_text(content, &code, &code_marks);
        }
        // People press Enter once in a comment and expect a new line.
        Event::SoftBreak | Event::HardBreak => content.push(json!({ "type": "hardBreak" })),
        Event::TaskListMarker(is_done) => {
            content.push(json!({ "type": "taskMark", "isDone": is_done }));
        }
        _ => {}
    }
}

fn flush_paragraph(blocks: &mut Vec<Value>, text: &mut Vec<Value>) {
    if !text.is_empty() {
        blocks.push(node("paragraph", std::mem::take(text)));
    }
}

fn take_task_mark(content: &mut [Value]) -> Option<bool> {
    let first = content.first_mut()?;
    let text = first["content"].as_array_mut()?;
    let is_done = text.first().filter(|child| kind(child) == "taskMark")?["isDone"].as_bool()?;
    text.remove(0);
    Some(is_done)
}

/// Jira refuses headings, tables, quotes and rules inside of lists and quotes.
fn simplified(blocks: Vec<Value>) -> Vec<Value> {
    let mut result = Vec::new();
    for block in blocks {
        match kind(&block) {
            "heading" => result.push(node("paragraph", children(&block).to_vec())),
            "blockquote" => result.extend(children(&block).iter().cloned()),
            "rule" => {}
            "table" => {
                for row in children(&block) {
                    let mut text = Vec::new();
                    for (index, cell) in children(row).iter().enumerate() {
                        if index > 0 {
                            push_text(&mut text, " | ", &[]);
                        }
                        for paragraph in children(cell) {
                            text.extend(children(paragraph).iter().cloned());
                        }
                    }
                    result.push(node("paragraph", text));
                }
            }
            _ => result.push(block),
        }
    }
    result
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn document(content: Value) -> Value {
        json!({ "type": "doc", "version": 1, "content": content })
    }

    fn paragraph(content: Value) -> Value {
        json!({ "type": "paragraph", "content": content })
    }

    fn text(text: &str) -> Value {
        plain_text(text)
    }

    fn marked(text: &str, marks: &[&str]) -> Value {
        let marks: Vec<Value> = marks.iter().map(|mark| json!({ "type": mark })).collect();
        marked_text(text, &marks)
    }

    #[track_caller]
    fn check(content: Value, markdown: &str) {
        let converted = to_markdown(&document(content));
        assert_eq!(converted.markdown, markdown);
        assert!(converted.can_edit, "{markdown:?} should survive an edit");
    }

    #[test]
    fn test_text() {
        check(
            json!([
                paragraph(json!([
                    marked("Steps: ", &["strong"]),
                    text("open "),
                    marked("a", &["em"]),
                    marked("b", &["em", "strong"]),
                    marked(" gone", &["strike"]),
                    text(" snake_case 2 * 3 "),
                    marked("let x = `1`;", &["code"]),
                    json!({ "type": "hardBreak" }),
                    text("next line"),
                ])),
                json!({ "type": "heading", "attrs": { "level": 2 }, "content": [text("Title")] }),
                json!({ "type": "rule" }),
            ]),
            "**Steps:** open *a**b*** ~~gone~~ snake_case 2 * 3 ``let x = `1`;``\nnext line\n\n\
             ## Title\n\n---",
        );
    }

    #[test]
    fn test_text_that_looks_like_markdown() {
        for literal in [
            "# not a heading",
            "- not a list",
            "1. not a list",
            "12) no",
            "> no",
            "**no** _no_ `no` ~~no~~",
            "[no](https://x.test)",
            "<b>no</b> &amp; C:\\_x\\",
            "---",
            "a_b_c * d",
            "[ ] no",
        ] {
            let converted = to_markdown(&document(json!([paragraph(json!([text(literal)]))])));
            assert!(
                converted.can_edit,
                "{literal:?} was written as {:?}",
                converted.markdown
            );
        }
    }

    #[test]
    fn test_lists() {
        let item = |content: Value| json!({ "type": "listItem", "content": content });
        check(
            json!([
                json!({ "type": "bulletList", "content": [
                    item(json!([
                        paragraph(json!([text("one")])),
                        json!({ "type": "orderedList", "attrs": { "order": 3 }, "content": [
                            item(json!([paragraph(json!([text("three")]))])),
                            item(json!([
                                paragraph(json!([text("four")])),
                                json!({ "type": "codeBlock", "attrs": { "language": "js" },
                                        "content": [text("a\n\nb")] }),
                            ])),
                        ] }),
                    ])),
                    item(json!([paragraph(json!([text("two")]))])),
                ] }),
                json!({ "type": "bulletList", "content": [
                    item(json!([paragraph(json!([text("another list")]))])),
                ] }),
            ]),
            "- one\n\n  3. three\n  4. four\n\n     ```js\n     a\n\n     b\n     ```\n- two\n\n\
             * another list",
        );
    }

    #[test]
    fn test_tasks() {
        let task = |state: &str, label: &str| {
            json!({ "type": "taskItem", "attrs": { "localId": "x", "state": state },
                    "content": [text(label)] })
        };
        check(
            json!([
                json!({ "type": "taskList", "attrs": { "localId": "y" }, "content": [
                task("DONE", "first"),
                json!({ "type": "taskList", "attrs": { "localId": "z" },
                        "content": [task("TODO", "nested")] }),
                task("TODO", "second"),
            ] })
            ]),
            "- [x] first\n  - [ ] nested\n- [ ] second",
        );
    }

    #[test]
    fn test_links_and_mentions() {
        let link = |label: &str, href: &str| {
            json!({ "type": "text", "text": label,
                    "marks": [{ "type": "link", "attrs": { "href": href } }] })
        };
        check(
            json!([paragraph(json!([
                json!({ "type": "mention",
                        "attrs": { "id": "712020:ab-c", "text": "@Maria R", "accessLevel": "" } }),
                text(" see "),
                link("the docs", "https://x.test/a_(b)"),
                text(" or "),
                link("https://x.test/a_b?c=d", "https://x.test/a_b?c=d"),
                text(" and "),
                json!({ "type": "inlineCard", "attrs": { "url": "https://x.test/browse/A-1" } }),
            ]))]),
            "[@Maria R](accountid:712020:ab-c) see [the docs](<https://x.test/a_(b)>) or \
             https://x.test/a_b?c=d and <https://x.test/browse/A-1>",
        );
    }

    #[test]
    fn test_tables_and_quotes() {
        let cell = |kind: &str, label: &str| {
            json!({ "type": kind, "attrs": { "colspan": 1 },
                    "content": [paragraph(json!([text(label)]))] })
        };
        check(
            json!([
                json!({ "type": "table", "attrs": { "layout": "default" }, "content": [
                    { "type": "tableRow",
                      "content": [cell("tableHeader", "a"), cell("tableHeader", "b")] },
                    { "type": "tableRow",
                      "content": [cell("tableCell", "1 | 2"), cell("tableCell", "3")] },
                ] }),
                json!({ "type": "blockquote", "content": [
                    paragraph(json!([text("one")])), paragraph(json!([text("two")])),
                ] }),
            ]),
            "| a | b |\n| --- | --- |\n| 1 \\| 2 | 3 |\n\n> one\n>\n> two",
        );
    }

    #[test]
    fn test_what_markdown_cannot_write_is_shown_but_not_editable() {
        let cases = [
            (
                json!({ "type": "panel", "attrs": { "panelType": "info" },
                        "content": [paragraph(json!([text("careful")]))] }),
                "> careful",
            ),
            (
                json!({ "type": "mediaSingle", "attrs": { "layout": "center" }, "content": [
                    { "type": "media", "attrs": { "id": "1", "type": "file", "alt": "a.png" } },
                ] }),
                "*Attachment: a.png*",
            ),
            (
                paragraph(json!([json!({ "type": "text", "text": "red", "marks": [
                    { "type": "textColor", "attrs": { "color": "#ff0000" } }] })])),
                "red",
            ),
            (
                paragraph(json!([json!({ "type": "status",
                                          "attrs": { "text": "DONE", "color": "green" } })])),
                "`DONE`",
            ),
            (
                json!({ "type": "somethingNew",
                        "content": [paragraph(json!([text("inside")]))] }),
                "inside",
            ),
        ];
        for (block, markdown) in cases {
            let document = to_markdown(&document(json!([block])));
            assert_eq!(document.markdown, markdown);
            assert!(!document.can_edit);
        }
    }

    #[test]
    fn test_media_are_found_between_blocks() {
        let media = |name: &str| {
            json!({ "type": "media", "attrs": {
                "id": "1", "type": "file", "alt": name, "width": 800, "height": 600,
            } })
        };
        let single = |name: &str| json!({ "type": "mediaSingle", "content": [media(name)] });
        let document = to_markdown(&document(json!([
            paragraph(json!([text("Über")])),
            single("a_1.png"),
            { "type": "expand", "attrs": { "title": "More" }, "content": [
                paragraph(json!([text("inside")])),
                { "type": "mediaGroup", "content": [media("b.mp4"), media("c.png")] },
            ] },
            { "type": "bulletList", "content": [
                { "type": "listItem", "content": [single("list.png")] },
            ] },
            { "type": "blockquote", "content": [single("quote.png")] },
            { "type": "mediaSingle", "content": [{ "type": "media", "attrs": {
                "type": "external", "url": "https://example.com/d.png", "alt": "d.png",
            } }] },
            { "type": "mediaSingle", "content": [
                { "type": "media", "attrs": { "id": "2", "type": "file" } },
            ] },
        ])));
        assert!(!document.can_edit);
        let found: Vec<_> = document
            .media
            .iter()
            .map(|media| {
                (
                    media.file_name.as_str(),
                    &document.markdown[media.range.clone()],
                    media.size,
                )
            })
            .collect();
        let size = Some((800., 600.));
        assert_eq!(
            found,
            [
                ("a_1.png", "*Attachment: a_1.png*", size),
                ("b.mp4", "*Attachment: b.mp4*", size),
                ("c.png", "*Attachment: c.png*", size),
            ]
        );
        assert!(
            document
                .markdown
                .starts_with("Über\n\n*Attachment: a_1.png*\n\n**More**\n\ninside\n\n"),
            "{}",
            document.markdown
        );
        assert!(document.markdown.contains("- *Attachment: list.png*"));
        assert!(
            document
                .markdown
                .contains("*Attachment: see the attachments*")
        );
    }

    #[test]
    fn test_blank_lines_from_the_editor_do_not_prevent_editing() {
        check(
            json!([
                paragraph(json!([text("\u{200c}")])),
                paragraph(json!([])),
                paragraph(json!([text("text "), json!({ "type": "hardBreak" })])),
            ]),
            "text",
        );
    }

    #[test]
    fn test_only_writes_what_jira_accepts() {
        assert_eq!(
            to_document("- # title\n  > quote\n\n**a `b` c**"),
            document(json!([
                { "type": "bulletList", "content": [{ "type": "listItem", "content": [
                    paragraph(json!([text("title")])), paragraph(json!([text("quote")])),
                ] }] },
                paragraph(json!([
                    marked("a ", &["strong"]), marked("b", &["code"]), marked(" c", &["strong"]),
                ])),
            ]))
        );
        assert_eq!(to_document(""), document(json!([])));
        assert_eq!(
            to_document("- [ ] a\n- b"),
            document(json!([{ "type": "bulletList", "content": [
                { "type": "listItem", "content": [paragraph(json!([text("[ ] "), text("a")]))] },
                { "type": "listItem", "content": [paragraph(json!([text("b")]))] },
            ] }]))
        );
    }
}
