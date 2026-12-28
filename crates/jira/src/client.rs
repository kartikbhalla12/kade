//! A small client for the parts of Jira Cloud that issues need.

use crate::{
    criteria::Criteria,
    document::{Document, to_document, to_markdown},
};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use collections::{HashMap, HashSet};
use futures::{AsyncReadExt as _, StreamExt as _, TryStreamExt as _, stream};
use gpui::{
    SharedString,
    http_client::{
        AsyncBody, HttpClient, HttpRequestExt as _, Method, RedirectPolicy, Request, Response,
        StatusCode, http::HeaderMap,
    },
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tempfile::TempDir;
use time::{
    Date, OffsetDateTime, format_description::well_known::Rfc3339, macros::format_description,
};
use url::Url;
use util::ResultExt as _;

const GATEWAY_URL: &str = "https://api.atlassian.com/ex/jira";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MAX_DOWNLOAD_SIZE: u64 = 200 * 1024 * 1024;
/// Images that are larger are not shown in place of a missing preview.
const MAX_ORIGINAL_PREVIEW_SIZE: u64 = 4 * 1024 * 1024;
/// How large the previews that Jira makes may be, in pixels.
pub const MAX_PREVIEW_LENGTH: u32 = 1200;
const MAX_REDIRECTS: usize = 5;
const MAX_FILE_NAME_LENGTH: usize = 200;
const MAX_LISTED_ISSUES: usize = 100;
const PAGE_SIZE: usize = 100;
const CONCURRENT_REQUESTS: usize = 4;
/// Shown for people whose accounts were deleted.
const DELETED_ACCOUNT: &str = "Former user";
const SUMMARY_FIELDS: [&str; 7] = [
    "summary",
    "status",
    "issuetype",
    "parent",
    "priority",
    "assignee",
    "updated",
];
const NOT_UNDERSTOOD: &str = "Jira sent an answer that Kade doesn't understand";
const URL_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

#[derive(Clone, Debug, PartialEq)]
pub struct User {
    pub account_id: SharedString,
    pub name: SharedString,
    pub avatar_url: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub key: SharedString,
    pub name: SharedString,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Filter {
    pub id: SharedString,
    pub name: SharedString,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StatusCategory {
    ToDo,
    InProgress,
    Done,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub name: SharedString,
    pub category: StatusCategory,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParentIssue {
    pub key: SharedString,
    pub summary: SharedString,
}

#[derive(Clone, Debug, PartialEq)]
pub struct IssueSummary {
    pub key: SharedString,
    pub summary: SharedString,
    pub status: Status,
    /// Such as "Bug". The names are chosen by each site.
    pub kind: SharedString,
    pub is_subtask: bool,
    /// The epic, or for a subtask the issue that it is a part of.
    pub parent: Option<ParentIssue>,
    pub priority: Option<SharedString>,
    pub assignee: Option<User>,
    pub updated_at: OffsetDateTime,
}

#[derive(Clone, Debug, PartialEq)]
pub struct IssueList {
    pub issues: Vec<IssueSummary>,
    /// Whether more issues match than were loaded.
    pub has_more: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum IssueQuery {
    /// Unfinished issues that are assigned to the user, and those finished lately.
    Mine {
        project: Option<SharedString>,
    },
    /// Everyone's issues in the open sprints.
    Sprint {
        project: Option<SharedString>,
    },
    Filter(SharedString),
    /// Plain words, an issue key, or JQL.
    Search {
        text: SharedString,
        project: Option<SharedString>,
    },
}

impl IssueQuery {
    /// Whether Jira can look for only some of these issues. JQL that the user wrote is
    /// sent as it is.
    pub fn can_be_narrowed(&self) -> bool {
        !matches!(self, Self::Search { text, .. } if is_jql(text))
    }
}

/// A change of status that is possible now.
#[derive(Clone, Debug, PartialEq)]
pub struct Transition {
    pub id: SharedString,
    pub name: SharedString,
    pub to: Status,
    /// The names of fields that Jira wants filled in first, which only the
    /// website can do.
    pub missing_fields: Vec<SharedString>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub id: SharedString,
    pub name: SharedString,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldValue {
    Empty,
    Text(SharedString),
    Number(f64),
    /// As Jira writes it: "2026-12-31".
    Date(SharedString),
    User(User),
    Choice(Choice),
    Choices(Vec<Choice>),
    Labels(Vec<SharedString>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    Text,
    Number,
    Date,
    User,
    Choice(Vec<Choice>),
    Choices(Vec<Choice>),
    Labels,
    /// A sprint of one of the project's boards. The choices are loaded separately.
    Sprint,
    /// Shown, but can only be changed on the website.
    Other,
}

/// A detail in the sidebar.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub id: SharedString,
    pub name: SharedString,
    pub kind: FieldKind,
    pub value: FieldValue,
    /// Whether the user may change it, going by the issue's edit screen.
    pub can_edit: bool,
    pub is_required: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Comment {
    pub id: SharedString,
    pub author: User,
    pub body: Document,
    pub created_at: OffsetDateTime,
    pub is_edited: bool,
    /// Whether the user wrote it.
    pub is_mine: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub author: User,
    pub field: SharedString,
    pub from: Option<SharedString>,
    pub to: Option<SharedString>,
    pub changed_at: OffsetDateTime,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Attachment {
    pub id: SharedString,
    pub name: SharedString,
    pub size: u64,
    /// Such as "image/png".
    pub mime_type: Option<SharedString>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentKind {
    Image,
    Video,
    /// Only for files that can be played.
    Audio,
    Other,
}

impl Attachment {
    pub fn kind(&self) -> AttachmentKind {
        let extension = self
            .name
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_ascii_lowercase())
            .unwrap_or_default();
        match extension.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" => return AttachmentKind::Image,
            "mp4" | "m4v" | "mov" | "webm" | "mkv" | "avi" | "wmv" => {
                return AttachmentKind::Video;
            }
            _ => {}
        }
        if media_viewer::can_play_audio(std::path::Path::new(self.name.as_ref())) {
            return AttachmentKind::Audio;
        }
        let mime_type = self.mime_type.as_deref().unwrap_or_default();
        if mime_type.starts_with("image/") {
            AttachmentKind::Image
        } else if mime_type.starts_with("video/") {
            AttachmentKind::Video
        } else {
            AttachmentKind::Other
        }
    }
}

/// Gives access to a file without signing in, so it must not be logged or shown.
pub struct SecretUrl(String);

impl SecretUrl {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretUrl {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SecretUrl(…)")
    }
}

/// A download that is deleted together with this, unless it is kept.
pub struct TemporaryFile {
    folder: TempDir,
    path: PathBuf,
}

impl TemporaryFile {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Leaves the file where it is for good.
    pub fn keep(&mut self) -> PathBuf {
        self.folder.disable_cleanup(true);
        self.path.clone()
    }
}

enum FileAnswer {
    File(Response<AsyncBody>),
    MovedTo(Url),
}

#[derive(Clone, Debug, PartialEq)]
pub struct IssueLink {
    /// Such as "blocks" or "is blocked by".
    pub relation: SharedString,
    pub issue: IssueSummary,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Issue {
    pub summary: IssueSummary,
    pub project: Project,
    pub parent: Option<IssueSummary>,
    pub description: Option<Document>,
    pub can_edit_summary: bool,
    pub can_edit_description: bool,
    pub created_at: OffsetDateTime,
    /// Assignee, reporter, priority, sprint, story points, labels and due date
    /// first, then the custom fields that are on the edit screen or filled in.
    pub fields: Vec<Field>,
    pub transitions: Vec<Transition>,
    pub subtasks: Vec<IssueSummary>,
    pub links: Vec<IssueLink>,
    pub attachments: Vec<Attachment>,
    /// Oldest first.
    pub comments: Vec<Comment>,
    /// Newest first.
    pub history: Vec<Change>,
}

/// Signed in to one site. Cheap to clone.
#[derive(Clone)]
pub struct JiraClient {
    http_client: Arc<dyn HttpClient>,
    /// Such as "https://example.atlassian.net", without a slash at the end.
    site: SharedString,
    /// Where requests go: the site, or Atlassian's gateway for tokens with scopes.
    api_url: SharedString,
    authorization: Arc<str>,
    user: User,
}

/// Adds the scheme and drops the path, so that any pasted link to the site works.
/// Fails for anything but https, because the token is sent there.
pub fn parse_site(address: &str) -> Result<SharedString> {
    const INVALID: &str =
        "This is not the address of a Jira site, such as https://example.atlassian.net";
    let address = address.trim();
    let url = if address.contains("://") {
        Url::parse(address)
    } else {
        Url::parse(&format!("https://{address}"))
    }
    .ok()
    .context(INVALID)?;
    ensure!(
        url.scheme() == "https",
        "The address of the Jira site has to start with https://"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        INVALID
    );
    let host = url
        .host_str()
        .filter(|host| host.contains('.'))
        .context(INVALID)?;
    Ok(match url.port() {
        Some(port) => format!("https://{host}:{port}"),
        None => format!("https://{host}"),
    }
    .into())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserNode {
    account_id: Option<String>,
    display_name: Option<String>,
    avatar_urls: Option<HashMap<String, String>>,
    active: Option<bool>,
    account_type: Option<String>,
}

impl UserNode {
    fn is_active_person(&self) -> bool {
        self.active != Some(false)
            && self
                .account_type
                .as_deref()
                .is_none_or(|account_type| account_type == "atlassian")
    }

    fn into_user(self) -> User {
        User {
            account_id: self.account_id.unwrap_or_default().into(),
            name: self
                .display_name
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| DELETED_ACCOUNT.to_string())
                .into(),
            avatar_url: self
                .avatar_urls
                .and_then(|mut urls| urls.remove("48x48"))
                .map(Into::into),
        }
    }
}

fn user_or_deleted(user: Option<UserNode>) -> User {
    user.map_or_else(
        || User {
            account_id: SharedString::default(),
            name: DELETED_ACCOUNT.into(),
            avatar_url: None,
        },
        UserNode::into_user,
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusNode {
    name: Option<String>,
    status_category: Option<StatusCategoryNode>,
}

#[derive(Deserialize)]
struct StatusCategoryNode {
    key: Option<String>,
}

fn status(node: Option<StatusNode>) -> Status {
    let (name, category) = node.map_or((None, None), |node| (node.name, node.status_category));
    Status {
        name: name.unwrap_or_default().into(),
        category: match category.and_then(|category| category.key).as_deref() {
            Some("done") => StatusCategory::Done,
            Some("indeterminate") => StatusCategory::InProgress,
            _ => StatusCategory::ToDo,
        },
    }
}

#[derive(Deserialize)]
struct KindNode {
    name: Option<String>,
    subtask: Option<bool>,
}

#[derive(Deserialize)]
struct NameNode {
    name: Option<String>,
}

#[derive(Default, Deserialize)]
struct SummaryFields {
    summary: Option<String>,
    status: Option<StatusNode>,
    issuetype: Option<KindNode>,
    parent: Option<Box<SummaryNode>>,
    priority: Option<NameNode>,
    assignee: Option<UserNode>,
    updated: Option<String>,
}

#[derive(Deserialize)]
struct SummaryNode {
    key: String,
    fields: Option<SummaryFields>,
}

impl SummaryNode {
    /// Jira leaves the date and the assignee out of linked issues.
    fn into_summary(self) -> IssueSummary {
        let fields = self.fields.unwrap_or_default();
        let (kind, is_subtask) = fields
            .issuetype
            .map_or((None, None), |kind| (kind.name, kind.subtask));
        IssueSummary {
            key: self.key.into(),
            summary: fields.summary.unwrap_or_default().into(),
            status: status(fields.status),
            kind: kind.unwrap_or_default().into(),
            is_subtask: is_subtask.unwrap_or_default(),
            parent: fields.parent.map(|parent| ParentIssue {
                key: parent.key.into(),
                summary: parent
                    .fields
                    .and_then(|fields| fields.summary)
                    .unwrap_or_default()
                    .into(),
            }),
            priority: fields
                .priority
                .and_then(|priority| priority.name)
                .map(Into::into),
            assignee: fields.assignee.map(UserNode::into_user),
            updated_at: time_or_epoch(fields.updated.as_deref()),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchPage {
    issues: Option<Vec<SummaryNode>>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct ProjectNode {
    key: String,
    name: String,
}

#[derive(Deserialize)]
struct FilterNode {
    id: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ValuesPage<T> {
    // Comments are the only list with its own name.
    #[serde(alias = "comments")]
    values: Vec<T>,
    total: Option<usize>,
    is_last: Option<bool>,
}

#[derive(Deserialize)]
struct IssueNode {
    key: String,
    fields: Value,
    names: Option<HashMap<String, String>>,
    schema: Option<HashMap<String, SchemaNode>>,
    editmeta: Option<EditMetaNode>,
}

#[derive(Deserialize)]
struct EditMetaNode {
    fields: Option<HashMap<String, FieldMetaNode>>,
}

#[derive(Deserialize)]
struct SchemaNode {
    #[serde(rename = "type", default)]
    kind: String,
    items: Option<String>,
    custom: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FieldMetaNode {
    name: Option<String>,
    required: Option<bool>,
    has_default_value: Option<bool>,
    operations: Option<Vec<String>>,
    schema: Option<SchemaNode>,
    allowed_values: Option<Vec<Value>>,
}

impl FieldMetaNode {
    fn can_set(&self) -> bool {
        self.operations
            .iter()
            .flatten()
            .any(|operation| operation == "set")
    }
}

#[derive(Deserialize)]
struct TransitionsNode {
    transitions: Vec<TransitionNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TransitionNode {
    id: String,
    name: String,
    to: Option<StatusNode>,
    is_available: Option<bool>,
    fields: Option<HashMap<String, FieldMetaNode>>,
}

impl TransitionNode {
    fn into_transition(self, issue_fields: &Value) -> Transition {
        let mut missing_fields: Vec<SharedString> = self
            .fields
            .into_iter()
            .flatten()
            .filter(|(id, field)| {
                field.required == Some(true)
                    && field.has_default_value != Some(true)
                    && issue_fields.get(id).is_none_or(is_blank)
            })
            .map(|(id, field)| field.name.unwrap_or(id).into())
            .collect();
        missing_fields.sort();
        Transition {
            id: self.id.into(),
            name: self.name.into(),
            to: status(self.to),
            missing_fields,
        }
    }
}

#[derive(Deserialize)]
struct CommentNode {
    id: String,
    author: Option<UserNode>,
    body: Option<Value>,
    created: Option<String>,
    updated: Option<String>,
}

#[derive(Deserialize)]
struct ChangeNode {
    author: Option<UserNode>,
    created: Option<String>,
    items: Option<Vec<ChangeItemNode>>,
}

#[derive(Deserialize)]
struct ChangeItemNode {
    field: Option<String>,
    #[serde(rename = "fromString")]
    from: Option<String>,
    #[serde(rename = "toString")]
    to: Option<String>,
}

#[derive(Deserialize)]
struct AttachmentNode {
    id: Value,
    filename: Option<String>,
    size: Option<u64>,
    #[serde(rename = "mimeType")]
    mime_type: Option<String>,
}

#[derive(Deserialize)]
struct LinkTypeNode {
    inward: Option<String>,
    outward: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkNode {
    #[serde(rename = "type")]
    kind: LinkTypeNode,
    inward_issue: Option<SummaryNode>,
    outward_issue: Option<SummaryNode>,
}

impl LinkNode {
    fn into_link(self) -> Option<IssueLink> {
        let (relation, issue) = match (self.outward_issue, self.inward_issue) {
            (Some(issue), _) => (self.kind.outward, issue),
            (None, Some(issue)) => (self.kind.inward, issue),
            (None, None) => return None,
        };
        Some(IssueLink {
            relation: relation.unwrap_or_default().into(),
            issue: issue.into_summary(),
        })
    }
}

#[derive(Deserialize)]
struct BoardNode {
    id: u64,
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct SprintNode {
    id: u64,
    name: Option<String>,
    state: Option<String>,
}

impl SprintNode {
    fn into_choice(self) -> Choice {
        Choice {
            id: self.id.to_string().into(),
            name: self.name.unwrap_or_default().into(),
        }
    }
}

/// Parses dates such as "2026-12-18T16:35:01.123+0530". Only the missing colon in
/// the offset keeps them from being RFC 3339.
fn parse_time(text: &str) -> Option<OffsetDateTime> {
    let with_colon = text
        .len()
        .checked_sub(5)
        .and_then(|index| text.split_at_checked(index))
        .and_then(|(start, offset)| {
            let digits = offset.strip_prefix(['+', '-'])?;
            if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let (sign_and_hours, minutes) = offset.split_at_checked(3)?;
            Some(format!("{start}{sign_and_hours}:{minutes}"))
        });
    OffsetDateTime::parse(with_colon.as_deref().unwrap_or(text), &Rfc3339).ok()
}

fn time_or_epoch(text: Option<&str>) -> OffsetDateTime {
    let Some(text) = text else {
        return OffsetDateTime::UNIX_EPOCH;
    };
    parse_time(text).unwrap_or_else(|| {
        log::warn!("Jira sent a date that Kade doesn't understand: {text}");
        OffsetDateTime::UNIX_EPOCH
    })
}

fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(object) => object.is_empty(),
        Value::Bool(_) | Value::Number(_) => false,
    }
}

/// Jira is not consistent in whether IDs are strings.
fn id_string(value: &Value) -> Option<SharedString> {
    match value {
        Value::String(id) if !id.is_empty() => Some(id.clone().into()),
        Value::Number(id) => Some(id.to_string().into()),
        _ => None,
    }
}

fn parse<T: DeserializeOwned>(value: &Value) -> Result<T> {
    T::deserialize(value).context(NOT_UNDERSTOOD)
}

/// Like `parse`, for a field of an issue, which is null or missing when it's empty.
fn parse_field<T: DeserializeOwned>(fields: &Value, id: &str) -> Result<Option<T>> {
    match fields.get(id) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => parse(value).map(Some),
    }
}

/// The place of a field in the sidebar, for those that come before all others.
fn leading_position(id: &str, name: &str, schema: &SchemaNode) -> Option<usize> {
    match id {
        "assignee" => return Some(0),
        "reporter" => return Some(1),
        "priority" => return Some(2),
        "labels" => return Some(5),
        "duedate" => return Some(6),
        _ => {}
    }
    let custom = schema.custom.as_deref()?;
    if custom.ends_with(":gh-sprint") {
        return Some(3);
    }
    let is_story_points = custom.ends_with(":jsw-story-points")
        || schema.kind == "number"
            && ["story points", "story point estimate"]
                .iter()
                .any(|story_points| name.eq_ignore_ascii_case(story_points));
    is_story_points.then_some(4)
}

/// Whether the field has its own place in the view.
fn is_shown_elsewhere(id: &str) -> bool {
    matches!(
        id,
        "summary"
            | "description"
            | "comment"
            | "attachment"
            | "issuelinks"
            | "parent"
            | "subtasks"
            | "status"
            | "project"
            | "issuetype"
    )
}

/// Whether Jira keeps the custom field for itself, such as Rank and Development.
fn is_internal(custom: &str) -> bool {
    custom.starts_with("com.atlassian.jira.plugins.jira-development-integration-plugin:")
        || custom.starts_with("com.atlassian.jira.ext.charting:")
        || custom.starts_with("com.pyxis.greenhopper.jira:gh-epic-")
        || custom.ends_with(":gh-lexo-rank")
        || custom.ends_with(":gh-global-rank")
        || custom.ends_with(":jsw-issue-color")
}

fn choice(value: &Value) -> Option<Choice> {
    let name = value
        .get("value")
        .or_else(|| value.get("name"))
        .and_then(Value::as_str)?;
    Some(Choice {
        id: id_string(value.get("id")?)?,
        name: name.to_string().into(),
    })
}

fn field_kind(schema: &SchemaNode, meta: Option<&FieldMetaNode>) -> FieldKind {
    let custom = schema.custom.as_deref().unwrap_or_default();
    let choices = || -> Vec<Choice> {
        meta.and_then(|meta| meta.allowed_values.as_ref())
            .into_iter()
            .flatten()
            .filter(|value| value.get("disabled") != Some(&Value::Bool(true)))
            .filter_map(choice)
            .collect()
    };
    match (schema.kind.as_str(), schema.items.as_deref()) {
        _ if custom.ends_with(":gh-sprint") => FieldKind::Sprint,
        ("user", _) => FieldKind::User,
        ("number", _) => FieldKind::Number,
        ("date", _) => FieldKind::Date,
        ("option" | "priority" | "resolution" | "version", _) => FieldKind::Choice(choices()),
        ("array", Some("option" | "version" | "component")) => FieldKind::Choices(choices()),
        ("array", Some("string")) if custom.is_empty() || custom.ends_with(":labels") => {
            FieldKind::Labels
        }
        // Text with several lines is a document, and apps have formats of their own.
        ("string", _)
            if custom.ends_with("customfieldtypes:textfield")
                || custom.ends_with("customfieldtypes:url") =>
        {
            FieldKind::Text
        }
        _ => FieldKind::Other,
    }
}

/// `None` when the value doesn't have the form that the kind calls for.
fn field_value(kind: &FieldKind, value: &Value) -> Option<FieldValue> {
    if is_blank(value) {
        return Some(FieldValue::Empty);
    }
    Some(match kind {
        FieldKind::Text => FieldValue::Text(value.as_str()?.to_string().into()),
        FieldKind::Number => FieldValue::Number(value.as_f64()?),
        FieldKind::Date => FieldValue::Date(value.as_str()?.to_string().into()),
        FieldKind::User => {
            let user = UserNode::deserialize(value).ok()?;
            user.account_id.as_ref()?;
            FieldValue::User(user.into_user())
        }
        FieldKind::Choice(_) => FieldValue::Choice(choice(value)?),
        FieldKind::Choices(_) => FieldValue::Choices(
            value
                .as_array()?
                .iter()
                .map(choice)
                .collect::<Option<Vec<_>>>()?,
        ),
        FieldKind::Labels => FieldValue::Labels(
            value
                .as_array()?
                .iter()
                .map(|label| Some(label.as_str()?.to_string().into()))
                .collect::<Option<Vec<_>>>()?,
        ),
        FieldKind::Sprint => {
            // Jira also lists the sprints that the issue was in before.
            let sprints = Vec::<SprintNode>::deserialize(value).ok()?;
            let sprint =
                sprints
                    .into_iter()
                    .max_by_key(|sprint| match sprint.state.as_deref() {
                        Some("active") => 2,
                        Some("future") => 1,
                        _ => 0,
                    })?;
            FieldValue::Choice(sprint.into_choice())
        }
        FieldKind::Other => return None,
    })
}

/// A value of any type as text. `None` when there is nothing that a person could read.
fn readable_text(value: &Value) -> Option<String> {
    let text = match value {
        Value::Null => return None,
        Value::Bool(true) => "Yes".to_string(),
        Value::Bool(false) => "No".to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.trim().to_string(),
        Value::Array(items) => items
            .iter()
            .filter_map(readable_text)
            .collect::<Vec<_>>()
            .join(", "),
        Value::Object(object) if object.get("type").and_then(Value::as_str) == Some("doc") => {
            to_markdown(value).markdown.trim().to_string()
        }
        Value::Object(object) => {
            let text = ["displayName", "value", "name", "title", "summary", "key"]
                .iter()
                .find_map(|key| object.get(*key).and_then(Value::as_str))?;
            match object.get("child").and_then(readable_text) {
                Some(child) => format!("{text} – {child}"),
                None => text.to_string(),
            }
        }
    };
    (!text.is_empty()).then_some(text)
}

fn other_value(schema: &SchemaNode, value: &Value) -> FieldValue {
    let text = if schema.kind == "datetime"
        && let Some(time) = value.as_str().and_then(parse_time)
        && let Ok(text) = time.format(format_description!("[year]-[month]-[day] [hour]:[minute]"))
    {
        Some(text)
    } else {
        readable_text(value)
    };
    text.map_or(FieldValue::Empty, |text| FieldValue::Text(text.into()))
}

fn sidebar_fields(issue: &IssueNode) -> Vec<Field> {
    let edit_fields = issue
        .editmeta
        .as_ref()
        .and_then(|editmeta| editmeta.fields.as_ref());
    let ids: HashSet<&String> = issue
        .fields
        .as_object()
        .into_iter()
        .flat_map(|fields| fields.keys())
        .chain(edit_fields.into_iter().flat_map(|fields| fields.keys()))
        .collect();

    let mut fields = Vec::new();
    for id in ids {
        if is_shown_elsewhere(id) {
            continue;
        }
        let meta = edit_fields.and_then(|fields| fields.get(id));
        let Some(schema) = issue
            .schema
            .as_ref()
            .and_then(|schema| schema.get(id))
            .or_else(|| meta.and_then(|meta| meta.schema.as_ref()))
        else {
            continue;
        };
        if schema.custom.as_deref().is_some_and(is_internal) {
            continue;
        }
        let name = issue
            .names
            .as_ref()
            .and_then(|names| names.get(id))
            .or_else(|| meta.and_then(|meta| meta.name.as_ref()))
            .unwrap_or(id);

        let raw_value = issue.fields.get(id).unwrap_or(&Value::Null);
        let mut kind = field_kind(schema, meta);
        let value = field_value(&kind, raw_value).unwrap_or_else(|| {
            kind = FieldKind::Other;
            other_value(schema, raw_value)
        });
        // Nothing can be picked when Jira doesn't say what is allowed.
        let has_choices = !matches!(
            &kind,
            FieldKind::Choice(choices) | FieldKind::Choices(choices) if choices.is_empty()
        );
        let can_edit =
            kind != FieldKind::Other && has_choices && meta.is_some_and(FieldMetaNode::can_set);

        let position = leading_position(id, name, schema);
        let is_empty = value == FieldValue::Empty;
        let is_wanted = if schema.custom.is_some() {
            meta.is_some() || !is_empty
        } else {
            // Jira has many system fields that are only of use to itself.
            position.is_some()
                || can_edit
                || !is_empty
                    && (meta.is_some()
                        || matches!(
                            id.as_str(),
                            "components"
                                | "fixVersions"
                                | "versions"
                                | "resolution"
                                | "environment"
                        ))
        };
        if !is_wanted {
            continue;
        }
        fields.push((
            position.unwrap_or(usize::MAX),
            Field {
                id: id.clone().into(),
                name: name.clone().into(),
                kind,
                value,
                can_edit,
                is_required: meta.is_some_and(|meta| meta.required == Some(true)),
            },
        ));
    }
    fields.sort_by_cached_key(|(position, field)| {
        (*position, field.name.to_lowercase(), field.id.clone())
    });
    fields.into_iter().map(|(_, field)| field).collect()
}

/// The JSON that sets the field to the value.
fn field_json(field: &Field, value: &FieldValue) -> Result<Value> {
    let name = &field.name;
    ensure!(
        field.can_edit && field.kind != FieldKind::Other,
        "{name} can only be changed on the website"
    );
    let is_empty = match value {
        FieldValue::Empty => true,
        FieldValue::Text(text) => text.trim().is_empty(),
        FieldValue::Choices(choices) => choices.is_empty(),
        FieldValue::Labels(labels) => labels.is_empty(),
        _ => false,
    };
    ensure!(!(is_empty && field.is_required), "{name} can't be empty");
    Ok(match (&field.kind, value) {
        (FieldKind::Choices(_) | FieldKind::Labels, FieldValue::Empty) => json!([]),
        (_, FieldValue::Empty) => Value::Null,
        (FieldKind::Text, FieldValue::Text(_)) if is_empty => Value::Null,
        (FieldKind::Text, FieldValue::Text(text)) => json!(text.as_str()),
        (FieldKind::Number, FieldValue::Number(number)) => {
            ensure!(number.is_finite(), "{name} needs a number");
            json!(number)
        }
        (FieldKind::Date, FieldValue::Date(date)) => {
            ensure!(
                Date::parse(date, format_description!("[year]-[month]-[day]")).is_ok(),
                "{name} needs a date such as 2026-12-31"
            );
            json!(date.as_str())
        }
        (FieldKind::User, FieldValue::User(user)) => {
            ensure!(
                !user.account_id.is_empty(),
                "{name} can't be set to a deleted account"
            );
            // The system fields are documented with `id`, user pickers take `accountId`.
            if matches!(field.id.as_str(), "assignee" | "reporter") {
                json!({ "id": user.account_id.as_str() })
            } else {
                json!({ "accountId": user.account_id.as_str() })
            }
        }
        (FieldKind::Choice(_), FieldValue::Choice(choice)) => json!({ "id": choice.id.as_str() }),
        (FieldKind::Choices(_), FieldValue::Choices(choices)) => choices
            .iter()
            .map(|choice| json!({ "id": choice.id.as_str() }))
            .collect(),
        (FieldKind::Labels, FieldValue::Labels(labels)) => {
            labels.iter().map(|label| json!(label.as_str())).collect()
        }
        (FieldKind::Sprint, FieldValue::Choice(sprint)) => json!(
            sprint
                .id
                .parse::<u64>()
                .ok()
                .with_context(|| format!("{name} needs a sprint"))?
        ),
        _ => bail!("{name} can't be set to this kind of value"),
    })
}

fn encode(text: &str) -> String {
    utf8_percent_encode(text, URL_COMPONENT).to_string()
}

/// Encodes a part of a URL's path. Dots are refused because they would lead to
/// another address, even when they are encoded.
fn path_segment(text: &str) -> Result<String> {
    ensure!(
        !matches!(text, "" | "." | ".."),
        "\"{text}\" is not something that Jira knows"
    );
    Ok(encode(text))
}

pub fn jql_string(text: &str) -> String {
    let mut quoted = String::from("\"");
    for character in text.chars() {
        match character {
            '"' | '\\' => quoted.extend(['\\', character]),
            _ if character.is_control() => quoted.push(' '),
            _ => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

/// Uppercase, when the text looks like the key of an issue.
fn issue_key(text: &str) -> Option<String> {
    let (project, number) = text.trim().split_once('-')?;
    let is_key = project.starts_with(|character: char| character.is_ascii_alphabetic())
        && project
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && !number.is_empty()
        && number.bytes().all(|byte| byte.is_ascii_digit());
    is_key.then(|| format!("{}-{number}", project.to_ascii_uppercase()))
}

/// Whether the text starts with a field and an operator, or with an order.
fn is_jql(text: &str) -> bool {
    let text = text.to_lowercase();
    let is_opening = |character: char| character == '(' || character.is_whitespace();
    let text = text.trim_start_matches(is_opening);
    if text.starts_with("order by ") {
        return true;
    }
    let text = text
        .strip_prefix("not ")
        .unwrap_or(text)
        .trim_start_matches(is_opening);
    let (field, rest) = if let Some(quoted) = text.strip_prefix('"') {
        let Some(parts) = quoted.split_once('"') else {
            return false;
        };
        parts
    } else {
        let end = text
            .find(|character: char| {
                !(character.is_alphanumeric() || matches!(character, '_' | '.' | '[' | ']'))
            })
            .unwrap_or(text.len());
        text.split_at(end)
    };
    if field.is_empty() {
        return false;
    }
    let rest = rest.trim_start();
    if rest.starts_with(['=', '~', '<', '>']) || rest.starts_with("!=") || rest.starts_with("!~") {
        return true;
    }
    // These operators are also plain words, so what follows has to fit as well.
    let mut words = rest.split_whitespace();
    let mut operator = words.next().unwrap_or_default();
    let is_negated = operator == "not";
    if is_negated {
        operator = words.next().unwrap_or_default();
    }
    let next = words.next().unwrap_or_default();
    match operator {
        "in" => next.contains('('),
        "is" if !is_negated => {
            let value = if next == "not" {
                words.next().unwrap_or_default()
            } else {
                next
            };
            matches!(value.trim_end_matches(')'), "empty" | "null")
        }
        "was" if !is_negated => matches!(next, "in" | "not") || next.starts_with(['"', '\'']),
        "changed" if !is_negated => matches!(
            next,
            "after" | "before" | "by" | "during" | "on" | "from" | "to"
        ),
        _ => operator.starts_with("in("),
    }
}

/// The words to search for. Punctuation is dropped, because Jira doesn't index it
/// and gives much of it a meaning in searches, as it does with "AND" and "OR" in
/// capitals.
fn search_words(text: &str) -> String {
    text.to_lowercase()
        .split(|character: char| {
            character.is_whitespace()
                || character.is_control()
                || character.is_ascii_punctuation() && !matches!(character, '_' | '.' | '\'')
        })
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `None` when there is nothing to search for.
fn query_jql(query: &IssueQuery, criteria: &Criteria) -> Result<Option<String>> {
    let (condition, project) = match query {
        IssueQuery::Mine { project } => (
            "assignee = currentUser() AND \
             (statusCategory != Done OR statusCategoryChangedDate >= -14d)"
                .to_string(),
            project.as_ref(),
        ),
        IssueQuery::Sprint { project } => ("sprint in openSprints()".to_string(), project.as_ref()),
        IssueQuery::Filter(id) => {
            ensure!(
                !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()),
                "Jira can't find this filter"
            );
            (format!("filter = {id}"), None)
        }
        IssueQuery::Search { text, .. } if is_jql(text) => {
            return Ok(Some(text.trim().to_string()));
        }
        IssueQuery::Search { text, project } => {
            let words = search_words(text);
            if words.is_empty() {
                return Ok(None);
            }
            (format!("text ~ {}", jql_string(&words)), project.as_ref())
        }
    };
    let project = project.map_or_else(String::new, |project| {
        format!(" AND project = {}", jql_string(project))
    });
    let criteria = criteria
        .jql()
        .map_or_else(String::new, |criteria| format!(" AND {criteria}"));
    Ok(Some(format!(
        "{condition}{project}{criteria} ORDER BY updated DESC"
    )))
}

/// Only the last part of the name, without anything that a file system or a reader
/// could misunderstand.
fn safe_file_name(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = name
        .chars()
        .map(|character| match character {
            ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            // These change the direction of text, which can disguise the extension.
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '_',
            _ if character.is_control() => '_',
            _ => character,
        })
        .collect();
    let name = name.trim_matches(|character: char| character == '.' || character.is_whitespace());
    if name.is_empty() {
        return "attachment".to_string();
    }
    if name.len() <= MAX_FILE_NAME_LENGTH {
        return name.to_string();
    }
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if extension.len() <= 20 => (stem, format!(".{extension}")),
        _ => (name, String::new()),
    };
    let mut shortened = String::new();
    for character in stem.chars() {
        if shortened.len() + character.len_utf8() + extension.len() > MAX_FILE_NAME_LENGTH {
            break;
        }
        shortened.push(character);
    }
    shortened + &extension
}

struct JiraResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl JiraResponse {
    fn json<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body).context(NOT_UNDERSTOOD)
    }

    /// Jira's own explanation, or nothing.
    fn message(&self) -> String {
        let Ok(body) = serde_json::from_slice::<Value>(&self.body) else {
            return String::new();
        };
        let mut messages: Vec<&str> = body
            .get("errorMessages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .chain(
                body.get("errors")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flat_map(|errors| errors.values()),
            )
            .filter_map(Value::as_str)
            .collect();
        if messages.is_empty() {
            messages.extend(body.get("message").and_then(Value::as_str));
        }
        messages
            .iter()
            .map(|message| message.trim().trim_end_matches('.'))
            .filter(|message| !message.is_empty())
            .collect::<Vec<_>>()
            .join(". ")
    }

    fn login_reason_is(&self, expected: &str) -> bool {
        self.headers
            .get("x-seraph-loginreason")
            .and_then(|reason| reason.to_str().ok())
            .is_some_and(|reason| reason.contains(expected))
    }

    /// Jira goes on without an account when it doesn't accept a token, so that some
    /// requests succeed and only find nothing.
    fn is_signed_out(&self) -> bool {
        self.status == StatusCode::UNAUTHORIZED || self.login_reason_is("AUTHENTICATED_FAILED")
    }

    fn error(&self) -> anyhow::Error {
        let message = self.message();
        if self.login_reason_is("AUTHENTICATION_DENIED") {
            return anyhow!(
                "Jira wants to check that you are a person. Sign in on the website, then try again"
            );
        }
        if self.is_signed_out() {
            return if message.to_lowercase().contains("scope") {
                anyhow!("The token lacks a scope that this needs. Create one with more scopes")
            } else {
                anyhow!("Jira no longer accepts this token. Connect again with a new one")
            };
        }
        match self.status.as_u16() {
            429 => match self
                .headers
                .get("retry-after")
                .and_then(|seconds| seconds.to_str().ok()?.parse::<u64>().ok())
            {
                Some(seconds) => {
                    anyhow!("Jira's request limit is used up. Try again in {seconds} seconds")
                }
                None => anyhow!("Jira's request limit is used up. Try again in a while"),
            },
            300..400 => anyhow!("The Jira site has moved to another address. Connect again"),
            403 if message.is_empty() => {
                anyhow!("The account does not have permission to do this in Jira")
            }
            403 => anyhow!("Jira does not allow this: {message}"),
            404 => anyhow!("Jira can't find this, or the account has no access to it"),
            500.. => anyhow!("Jira has a problem right now ({}). Try again", self.status),
            _ if message.is_empty() => anyhow!("Jira returned {}", self.status),
            _ => anyhow!("Jira refused this: {message}"),
        }
    }

    fn ensure_success(self) -> Result<Self> {
        if self.status.is_success() && !self.is_signed_out() {
            Ok(self)
        } else {
            Err(self.error())
        }
    }
}

/// Never follows redirects, so that the token only goes where it is meant to.
async fn start_request(
    http_client: &Arc<dyn HttpClient>,
    method: Method,
    url: &str,
    authorization: Option<&str>,
    body: Option<&Value>,
    timeout: Duration,
) -> Result<Response<AsyncBody>> {
    let mut request = Request::builder()
        .method(method)
        .uri(url)
        .header("User-Agent", "Kade")
        .follow_redirects(RedirectPolicy::NoFollow)
        .timeout(timeout);
    if let Some(authorization) = authorization {
        request = request.header("Authorization", authorization);
    }
    let body = match body {
        Some(body) => {
            request = request.header("Content-Type", "application/json");
            AsyncBody::from(serde_json::to_vec(body)?)
        }
        None => AsyncBody::empty(),
    };
    let request = request
        .body(body)
        // The error is left out because it is about the headers, which hold the token.
        .ok()
        .context("could not build the request to Jira")?;
    http_client
        .send(request)
        .await
        .context("could not reach Jira")
}

async fn read_response(mut response: Response<AsyncBody>) -> Result<JiraResponse> {
    let mut body = Vec::new();
    response
        .body_mut()
        .read_to_end(&mut body)
        .await
        .context("the connection to Jira was interrupted")?;
    Ok(JiraResponse {
        status: response.status(),
        headers: response.headers().clone(),
        body,
    })
}

async fn get(
    http_client: &Arc<dyn HttpClient>,
    url: &str,
    authorization: Option<&str>,
) -> Result<JiraResponse> {
    let response = start_request(
        http_client,
        Method::GET,
        url,
        authorization,
        None,
        REQUEST_TIMEOUT,
    )
    .await?;
    read_response(response).await
}

/// The address of the gateway for the site, or `None` when the site doesn't say.
async fn gateway_url(http_client: &Arc<dyn HttpClient>, site: &str) -> Result<Option<String>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct TenantInfo {
        cloud_id: String,
    }

    let response = get(http_client, &format!("{site}/_edge/tenant_info"), None).await?;
    if !response.status.is_success() {
        return Ok(None);
    }
    let Ok(TenantInfo { cloud_id }) = response.json() else {
        return Ok(None);
    };
    Ok(Some(format!("{GATEWAY_URL}/{}", path_segment(&cloud_id)?)))
}

impl JiraClient {
    /// Checks the token by asking Jira who it belongs to. Tokens with scopes are
    /// refused by the site itself, so those are tried through the gateway next.
    pub async fn connect(
        http_client: Arc<dyn HttpClient>,
        site: SharedString,
        email: &str,
        token: &str,
    ) -> Result<Self> {
        let (email, token) = (email.trim(), token.trim());
        ensure!(
            !email.is_empty() && !token.is_empty(),
            "Enter your email address and an API token"
        );
        let authorization: Arc<str> = format!(
            "Basic {}",
            BASE64_STANDARD.encode(format!("{email}:{token}"))
        )
        .into();

        let mut api_url = site.to_string();
        let mut response = get(
            &http_client,
            &format!("{api_url}/rest/api/3/myself"),
            Some(&authorization),
        )
        .await?;
        if response.is_signed_out()
            && let Some(gateway_url) = gateway_url(&http_client, &site).await?
        {
            api_url = gateway_url;
            response = get(
                &http_client,
                &format!("{api_url}/rest/api/3/myself"),
                Some(&authorization),
            )
            .await?;
        }

        if response.is_signed_out() {
            if response.message().to_lowercase().contains("scope") {
                bail!(
                    "The token lacks the scopes for Jira. Create one with read:jira-user, \
                     read:jira-work and write:jira-work"
                );
            }
            if response.login_reason_is("AUTHENTICATION_DENIED") {
                return Err(response.error());
            }
            bail!("Jira does not accept this email address and token");
        }
        let is_missing =
            response.status == StatusCode::NOT_FOUND || response.status.is_redirection();
        ensure!(!is_missing, "There is no Jira site at {site}");
        let user = response
            .ensure_success()?
            .json::<UserNode>()
            .ok()
            .filter(|user| user.account_id.is_some())
            .with_context(|| format!("There is no Jira site at {site}"))?
            .into_user();
        Ok(Self {
            http_client,
            site,
            api_url: api_url.into(),
            authorization,
            user,
        })
    }

    pub fn site(&self) -> &SharedString {
        &self.site
    }

    pub fn user(&self) -> &User {
        &self.user
    }

    pub fn issue_url(&self, key: &str) -> String {
        format!("{}/browse/{key}", self.site)
    }

    /// The path starts after "/rest/". Fails unless Jira reports success.
    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<JiraResponse> {
        self.send(method, path, body).await?.ensure_success()
    }

    async fn send(&self, method: Method, path: &str, body: Option<&Value>) -> Result<JiraResponse> {
        let response = start_request(
            &self.http_client,
            method,
            &format!("{}/rest/{path}", self.api_url),
            Some(&self.authorization),
            body,
            REQUEST_TIMEOUT,
        )
        .await?;
        read_response(response).await
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.request(Method::GET, path, None).await?.json()
    }

    /// Loads every page of a list. The path has to have a query already.
    async fn collect<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>> {
        let mut collected = Vec::new();
        loop {
            let page: ValuesPage<T> = self
                .get(&format!(
                    "{path}&startAt={}&maxResults={PAGE_SIZE}",
                    collected.len()
                ))
                .await?;
            let is_empty = page.values.is_empty();
            collected.extend(page.values);
            let is_last = page
                .is_last
                .unwrap_or_else(|| page.total.is_none_or(|total| collected.len() >= total));
            if is_empty || is_last {
                return Ok(collected);
            }
        }
    }

    /// The most recently viewed first.
    pub async fn projects(&self) -> Result<Vec<Project>> {
        let (recent, all) = futures::try_join!(
            self.get::<Vec<ProjectNode>>("api/3/project/recent"),
            self.collect::<ProjectNode>("api/3/project/search?orderBy=name"),
        )?;
        let mut seen = HashSet::default();
        Ok(recent
            .into_iter()
            .chain(all)
            .filter(|project| seen.insert(project.key.clone()))
            .map(|project| Project {
                key: project.key.into(),
                name: project.name.into(),
            })
            .collect())
    }

    pub async fn favorite_filters(&self) -> Result<Vec<Filter>> {
        let filters: Vec<FilterNode> = self.get("api/3/filter/favourite").await?;
        Ok(filters
            .into_iter()
            .map(|filter| Filter {
                id: filter.id.into(),
                name: filter.name.into(),
            })
            .collect())
    }

    /// The names of all priorities, the most important first.
    pub async fn priorities(&self) -> Result<Vec<SharedString>> {
        let priorities: Vec<NameNode> = self
            .collect("api/3/priority/search?onlyDefault=false")
            .await?;
        Ok(priorities
            .into_iter()
            .filter_map(|priority| priority.name)
            .map(Into::into)
            .collect())
    }

    pub async fn list(&self, query: &IssueQuery, criteria: &Criteria) -> Result<IssueList> {
        if let IssueQuery::Search { text, .. } = query
            && let Some(key) = issue_key(text)
            && let Some(issue) = self.find_issue(&key).await?
        {
            return Ok(IssueList {
                issues: vec![issue],
                has_more: false,
            });
        }

        let mut issues = Vec::new();
        let Some(jql) = query_jql(query, criteria)? else {
            return Ok(IssueList {
                issues,
                has_more: false,
            });
        };
        let mut next_page_token: Option<String> = None;
        loop {
            let mut body = json!({
                "jql": jql,
                "fields": SUMMARY_FIELDS,
                "maxResults": MAX_LISTED_ISSUES - issues.len(),
            });
            if let (Some(body), Some(token)) = (body.as_object_mut(), &next_page_token) {
                body.insert("nextPageToken".to_string(), json!(token));
            }
            let page: SearchPage = self
                .request(Method::POST, "api/3/search/jql", Some(&body))
                .await?
                .json()?;
            issues.extend(
                page.issues
                    .into_iter()
                    .flatten()
                    .map(SummaryNode::into_summary),
            );
            ensure!(
                page.next_page_token.is_none() || page.next_page_token != next_page_token,
                "Jira did not say how to load the rest of the issues"
            );
            next_page_token = page.next_page_token;
            if next_page_token.is_none() || issues.len() >= MAX_LISTED_ISSUES {
                break;
            }
        }
        if issues.is_empty() {
            // Jira also answers with an empty list when the token was revoked.
            self.request(Method::GET, "api/3/myself", None).await?;
        }
        let has_more = next_page_token.is_some() || issues.len() > MAX_LISTED_ISSUES;
        issues.truncate(MAX_LISTED_ISSUES);
        Ok(IssueList { issues, has_more })
    }

    /// `None` when there is no such issue. Text such as "utf-8" looks like a key too.
    async fn find_issue(&self, key: &str) -> Result<Option<IssueSummary>> {
        let path = format!(
            "api/3/issue/{}?fields={}",
            path_segment(key)?,
            SUMMARY_FIELDS.join(",")
        );
        let response = self.send(Method::GET, &path, None).await?;
        if response.status == StatusCode::NOT_FOUND && !response.is_signed_out() {
            return Ok(None);
        }
        let issue: SummaryNode = response.ensure_success()?.json()?;
        Ok(Some(issue.into_summary()))
    }

    pub async fn load(&self, key: &str) -> Result<Issue> {
        let issue_path = format!("api/3/issue/{}", path_segment(key)?);
        // The comments have pages of their own, and worklogs are not shown.
        let main_path =
            format!("{issue_path}?fields=*all,-comment,-worklog&expand=names,schema,editmeta");
        // Only this address is documented to include the fields of transitions.
        let transitions_path = format!("{issue_path}/transitions?expand=transitions.fields");
        let comments_path = format!("{issue_path}/comment?orderBy=created");
        let (issue, transitions, comments, history) = futures::try_join!(
            self.get::<IssueNode>(&main_path),
            self.get::<TransitionsNode>(&transitions_path),
            self.collect::<CommentNode>(&comments_path),
            async {
                let history = self.load_history(&issue_path).await;
                anyhow::Ok(history.log_err().unwrap_or_default())
            },
        )?;

        let fields = &issue.fields;
        let can_edit = |id: &str| {
            issue
                .editmeta
                .as_ref()
                .and_then(|editmeta| editmeta.fields.as_ref()?.get(id))
                .is_some_and(FieldMetaNode::can_set)
        };
        let project: ProjectNode = parse_field(fields, "project")?.context(NOT_UNDERSTOOD)?;
        let parent: Option<SummaryNode> = parse_field(fields, "parent")?;
        let subtasks: Vec<SummaryNode> = parse_field(fields, "subtasks")?.unwrap_or_default();
        let links: Vec<LinkNode> = parse_field(fields, "issuelinks")?.unwrap_or_default();
        let attachments: Vec<AttachmentNode> =
            parse_field(fields, "attachment")?.unwrap_or_default();
        Ok(Issue {
            summary: SummaryNode {
                key: issue.key.clone(),
                fields: Some(parse(fields)?),
            }
            .into_summary(),
            project: Project {
                key: project.key.into(),
                name: project.name.into(),
            },
            parent: parent.map(SummaryNode::into_summary),
            description: fields
                .get("description")
                .filter(|description| !is_blank(description))
                .map(to_markdown),
            can_edit_summary: can_edit("summary"),
            can_edit_description: can_edit("description"),
            created_at: time_or_epoch(fields.get("created").and_then(Value::as_str)),
            fields: sidebar_fields(&issue),
            transitions: transitions
                .transitions
                .into_iter()
                .filter(|transition| transition.is_available != Some(false))
                .map(|transition| transition.into_transition(fields))
                .collect(),
            subtasks: subtasks
                .into_iter()
                .map(SummaryNode::into_summary)
                .collect(),
            links: links.into_iter().filter_map(LinkNode::into_link).collect(),
            attachments: attachments
                .into_iter()
                .filter_map(|attachment| {
                    Some(Attachment {
                        id: id_string(&attachment.id)?,
                        name: attachment
                            .filename
                            .unwrap_or_else(|| "attachment".to_string())
                            .into(),
                        size: attachment.size.unwrap_or_default(),
                        mime_type: attachment.mime_type.map(Into::into),
                    })
                })
                .collect(),
            comments: comments
                .into_iter()
                .map(|comment| self.comment(comment))
                .collect(),
            history,
        })
    }

    fn comment(&self, comment: CommentNode) -> Comment {
        let author = user_or_deleted(comment.author);
        Comment {
            id: comment.id.into(),
            is_mine: author.account_id == self.user.account_id,
            author,
            body: to_markdown(
                &comment
                    .body
                    .unwrap_or_else(|| json!({ "type": "doc", "version": 1, "content": [] })),
            ),
            created_at: time_or_epoch(comment.created.as_deref()),
            is_edited: comment.updated.is_some() && comment.updated != comment.created,
        }
    }

    async fn load_history(&self, issue_path: &str) -> Result<Vec<Change>> {
        let entries: Vec<ChangeNode> = self.collect(&format!("{issue_path}/changelog?")).await?;
        let mut history = Vec::new();
        for entry in entries {
            let author = user_or_deleted(entry.author);
            let changed_at = time_or_epoch(entry.created.as_deref());
            for item in entry.items.into_iter().flatten() {
                let field = item.field.unwrap_or_default();
                if field == "Rank" {
                    continue;
                }
                let text = |text: Option<String>| {
                    text.filter(|text| !text.is_empty()).map(SharedString::from)
                };
                history.push(Change {
                    author: author.clone(),
                    field: field.into(),
                    from: text(item.from),
                    to: text(item.to),
                    changed_at,
                });
            }
        }
        history.sort_by_key(|change| std::cmp::Reverse(change.changed_at));
        Ok(history)
    }

    pub async fn set_status(&self, key: &str, transition_id: &str) -> Result<()> {
        self.request(
            Method::POST,
            &format!("api/3/issue/{}/transitions", path_segment(key)?),
            Some(&json!({ "transition": { "id": transition_id } })),
        )
        .await?;
        Ok(())
    }

    async fn update_field(&self, key: &str, field_id: &str, value: Value) -> Result<()> {
        let mut fields = serde_json::Map::new();
        fields.insert(field_id.to_string(), value);
        self.request(
            Method::PUT,
            &format!("api/3/issue/{}", path_segment(key)?),
            Some(&json!({ "fields": fields })),
        )
        .await?;
        Ok(())
    }

    pub async fn set_field(&self, key: &str, field: &Field, value: &FieldValue) -> Result<()> {
        self.update_field(key, &field.id, field_json(field, value)?)
            .await
    }

    pub async fn set_summary(&self, key: &str, summary: &str) -> Result<()> {
        let summary = summary.trim();
        ensure!(!summary.is_empty(), "The summary can't be empty");
        self.update_field(key, "summary", json!(summary)).await
    }

    pub async fn set_description(&self, key: &str, markdown: &str) -> Result<()> {
        let description = if markdown.trim().is_empty() {
            Value::Null
        } else {
            to_document(markdown)
        };
        self.update_field(key, "description", description).await
    }

    /// People that the field can be set to.
    pub async fn find_users(&self, key: &str, field_id: &str, text: &str) -> Result<Vec<User>> {
        let text = text.trim();
        // The search among everyone needs a text. The people who can be assigned are
        // good suggestions until there is one.
        let path = if field_id == "assignee" || text.is_empty() {
            format!(
                "api/3/user/assignable/search?issueKey={}&query={}&maxResults=50",
                encode(key),
                encode(text)
            )
        } else {
            format!("api/3/user/search?query={}&maxResults=50", encode(text))
        };
        let users: Vec<UserNode> = self.get(&path).await?;
        Ok(users
            .into_iter()
            .filter(|user| user.account_id.is_some() && user.is_active_person())
            .map(UserNode::into_user)
            .collect())
    }

    pub async fn find_labels(&self, text: &str) -> Result<Vec<SharedString>> {
        let labels: ValuesPage<String> = self
            .get(&format!(
                "api/3/label?query={}&maxResults=50",
                encode(text.trim())
            ))
            .await?;
        Ok(labels.values.into_iter().map(Into::into).collect())
    }

    /// The active and future sprints of the project's boards.
    pub async fn sprints(&self, project: &str) -> Result<Vec<Choice>> {
        let boards: Vec<BoardNode> = self
            .collect(&format!(
                "agile/1.0/board?projectKeyOrId={}",
                encode(project)
            ))
            .await?;
        let requests: Vec<_> = boards
            .into_iter()
            .filter(|board| board.kind.as_deref() != Some("kanban"))
            .map(|board| self.board_sprints(board.id))
            .collect();
        let sprints: Vec<Vec<SprintNode>> = stream::iter(requests)
            .buffered(CONCURRENT_REQUESTS)
            .try_collect()
            .await?;
        let mut sprints: Vec<SprintNode> = sprints.into_iter().flatten().collect();
        // Boards can show each other's sprints.
        let mut seen = HashSet::default();
        sprints.retain(|sprint| seen.insert(sprint.id));
        sprints.sort_by_key(|sprint| sprint.state.as_deref() != Some("active"));
        Ok(sprints.into_iter().map(SprintNode::into_choice).collect())
    }

    async fn board_sprints(&self, board_id: u64) -> Result<Vec<SprintNode>> {
        let path = format!("agile/1.0/board/{board_id}/sprint?state=active,future");
        let first_page = self
            .send(
                Method::GET,
                &format!("{path}&startAt=0&maxResults={PAGE_SIZE}"),
                None,
            )
            .await?;
        if first_page.status == StatusCode::BAD_REQUEST {
            // The board doesn't have sprints.
            return Ok(Vec::new());
        }
        let first_page: ValuesPage<SprintNode> = first_page.ensure_success()?.json()?;
        if first_page.is_last == Some(false) {
            return self.collect(&path).await;
        }
        Ok(first_page.values)
    }

    pub async fn add_comment(&self, key: &str, markdown: &str) -> Result<()> {
        ensure!(!markdown.trim().is_empty(), "The comment can't be empty");
        self.request(
            Method::POST,
            &format!("api/3/issue/{}/comment", path_segment(key)?),
            Some(&json!({ "body": to_document(markdown) })),
        )
        .await?;
        Ok(())
    }

    pub async fn edit_comment(&self, key: &str, id: &str, markdown: &str) -> Result<()> {
        ensure!(!markdown.trim().is_empty(), "The comment can't be empty");
        let path = format!(
            "api/3/issue/{}/comment/{}",
            path_segment(key)?,
            path_segment(id)?
        );
        // The restriction to a group or role is part of what is saved, so it's sent
        // along to keep the comment from becoming visible to everyone. Replies take
        // it from the comment that they answer, and Jira refuses it for them.
        let comment: Value = self.get(&path).await?;
        let mut body = json!({ "body": to_document(markdown) });
        if let (Some(body), Some(visibility), None | Some(Value::Null)) = (
            body.as_object_mut(),
            comment
                .get("visibility")
                .filter(|visibility| !is_blank(visibility)),
            comment.get("parentId"),
        ) {
            body.insert("visibility".to_string(), visibility.clone());
        }
        self.request(Method::PUT, &path, Some(&body)).await?;
        Ok(())
    }

    pub async fn delete_comment(&self, key: &str, id: &str) -> Result<()> {
        let path = format!(
            "api/3/issue/{}/comment/{}",
            path_segment(key)?,
            path_segment(id)?
        );
        self.request(Method::DELETE, &path, None).await?;
        Ok(())
    }

    /// Saves it to a temporary folder. `on_progress` gets the number of bytes that
    /// have arrived.
    pub async fn download(
        &self,
        attachment: &Attachment,
        on_progress: impl Fn(u64) + Send,
    ) -> Result<TemporaryFile> {
        ensure_size(attachment, attachment.size)?;
        let response = self.open_file(&content_path(attachment)?).await?;

        let folder = tempfile::Builder::new()
            .prefix("kade-jira-")
            .tempdir()
            .context("could not create a temporary folder")?;
        let path = folder.path().join(safe_file_name(&attachment.name));
        let mut file = std::fs::File::create(&path).context("could not save the attachment")?;
        read_file(response, attachment, &mut file, on_progress).await?;
        file.flush().context("could not save the attachment")?;
        Ok(TemporaryFile { folder, path })
    }

    /// The content of the file, for one that is shown and not saved.
    pub async fn read(
        &self,
        attachment: &Attachment,
        on_progress: impl Fn(u64) + Send,
    ) -> Result<Vec<u8>> {
        ensure_size(attachment, attachment.size)?;
        let response = self.open_file(&content_path(attachment)?).await?;
        let mut content = Vec::new();
        read_file(response, attachment, &mut content, on_progress).await?;
        Ok(content)
    }

    /// A small version of an image or video that Jira made, or else the image itself
    /// if it is small.
    pub async fn preview(&self, attachment: &Attachment) -> Result<Vec<u8>> {
        let path = format!(
            "api/3/attachment/thumbnail/{}?fallbackToDefault=false\
             &width={MAX_PREVIEW_LENGTH}&height={MAX_PREVIEW_LENGTH}",
            path_segment(&attachment.id)?
        );
        let preview = async {
            let response = self.open_file(&path).await?;
            let mut content = Vec::new();
            read_file(response, attachment, &mut content, |_| {}).await?;
            ensure!(!content.is_empty(), "the preview is empty");
            anyhow::Ok(content)
        }
        .await;
        match preview {
            Err(_)
                if attachment.kind() == AttachmentKind::Image
                    && attachment.size <= MAX_ORIGINAL_PREVIEW_SIZE =>
            {
                self.read(attachment, |_| {}).await
            }
            preview => preview,
        }
    }

    /// Where the file can be read without the token, for a player that loads it by
    /// itself.
    pub async fn streaming_url(&self, attachment: &Attachment) -> Result<SecretUrl> {
        let mut url = self.file_url(&content_path(attachment)?)?;
        for _ in 0..=MAX_REDIRECTS {
            match self.request_file(&url).await? {
                FileAnswer::File(_) => bail!("Jira only sends this attachment itself"),
                FileAnswer::MovedTo(next) if !self.is_jira(&next)? => {
                    return Ok(SecretUrl(next.into()));
                }
                FileAnswer::MovedTo(next) => url = next,
            }
        }
        bail!("Jira did not say where the attachment is")
    }

    async fn open_file(&self, path: &str) -> Result<Response<AsyncBody>> {
        let mut url = self.file_url(path)?;
        for _ in 0..=MAX_REDIRECTS {
            match self.request_file(&url).await? {
                FileAnswer::File(response) => return Ok(response),
                FileAnswer::MovedTo(next) => url = next,
            }
        }
        bail!("Jira did not say where the attachment is")
    }

    /// The path starts after "/rest/".
    fn file_url(&self, path: &str) -> Result<Url> {
        Url::parse(&format!("{}/rest/{path}", self.api_url))
            .context("the address of the attachment is not valid")
    }

    fn is_jira(&self, url: &Url) -> Result<bool> {
        let api_url = Url::parse(&self.api_url).context("the address of Jira is not valid")?;
        Ok(url.origin() == api_url.origin())
    }

    /// Jira redirects to a file storage on another host, which must not get the token.
    async fn request_file(&self, url: &Url) -> Result<FileAnswer> {
        let is_jira = self.is_jira(url)?;
        let response = start_request(
            &self.http_client,
            Method::GET,
            url.as_str(),
            is_jira.then_some(self.authorization.as_ref()),
            None,
            DOWNLOAD_TIMEOUT,
        )
        .await;
        let response = if is_jira {
            response?
        } else {
            // The error is left out because it can hold the address, which gives
            // access to the file.
            response
                .ok()
                .context("could not reach Jira's file storage")?
        };
        if response.status().is_success() {
            return Ok(FileAnswer::File(response));
        }
        if !response.status().is_redirection() {
            ensure!(
                is_jira,
                "Jira's file storage returned {}",
                response.status()
            );
            return Err(read_response(response).await?.error());
        }
        response
            .headers()
            .get("location")
            .and_then(|location| url.join(location.to_str().ok()?).ok())
            .filter(|url| url.scheme() == "https")
            .map(FileAnswer::MovedTo)
            .context("Jira did not say where the attachment is")
    }
}

fn content_path(attachment: &Attachment) -> Result<String> {
    Ok(format!(
        "api/3/attachment/content/{}",
        path_segment(&attachment.id)?
    ))
}

fn ensure_size(attachment: &Attachment, size: u64) -> Result<()> {
    ensure!(
        size <= MAX_DOWNLOAD_SIZE,
        "{} is larger than 200 MB. Download it on the website",
        attachment.name
    );
    Ok(())
}

async fn read_file(
    mut response: Response<AsyncBody>,
    attachment: &Attachment,
    target: &mut (impl Write + Send),
    on_progress: impl Fn(u64) + Send,
) -> Result<()> {
    let mut buffer = vec![0; 64 * 1024];
    let mut size = 0;
    loop {
        let count = response
            .body_mut()
            .read(&mut buffer)
            .await
            // The error is left out because it can hold the address, which gives
            // access to the file.
            .ok()
            .context("the download was interrupted")?;
        let Some(chunk) = buffer.get(..count).filter(|chunk| !chunk.is_empty()) else {
            return Ok(());
        };
        size += count as u64;
        ensure_size(attachment, size)?;
        target
            .write_all(chunk)
            .context("could not save the attachment")?;
        on_progress(size);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::criteria::Criterion;
    use gpui::{TestAppContext, http_client::FakeHttpClient};
    use pretty_assertions::assert_eq;
    use std::sync::Mutex;

    const SITE: &str = "https://example.atlassian.net";
    const MEDIA_URL: &str = "https://api.media.atlassian.com/file/1?token=media-secret";

    pub(crate) struct Sent {
        url: String,
        body: Value,
        authorization: Option<String>,
    }

    pub(crate) type Requests = Arc<Mutex<Vec<Sent>>>;

    /// Answers each request with the status and JSON that `answer` gives for its
    /// method, URL and body. A list in "bytes" is sent as it is.
    fn fake_http(
        answer: impl Fn(&str, &Value) -> (u16, Value) + Send + Sync + 'static,
    ) -> (Arc<dyn HttpClient>, Requests) {
        let requests = Requests::default();
        let answer = Arc::new(answer);
        let http_client: Arc<dyn HttpClient> = FakeHttpClient::create({
            let requests = requests.clone();
            move |mut request| {
                let requests = requests.clone();
                let answer = answer.clone();
                async move {
                    let mut body = Vec::new();
                    request.body_mut().read_to_end(&mut body).await?;
                    let body = serde_json::from_slice(&body).unwrap_or_default();
                    let url = format!("{} {}", request.method(), request.uri());
                    let authorization = request
                        .headers()
                        .get("Authorization")
                        .and_then(|value| value.to_str().ok())
                        .map(ToString::to_string);
                    let (status, response) = answer(&url, &body);
                    requests
                        .lock()
                        .expect("requests should not be poisoned")
                        .push(Sent {
                            url,
                            body,
                            authorization,
                        });
                    let mut builder = Response::builder().status(status);
                    if let Some(location) = response.get("location").and_then(Value::as_str) {
                        builder = builder.header("Location", location);
                    }
                    let body = match response.get("bytes") {
                        Some(bytes) => serde_json::from_value(bytes.clone())?,
                        None => serde_json::to_vec(&response)?,
                    };
                    Ok(builder.body(body.into())?)
                }
            }
        });
        (http_client, requests)
    }

    pub(crate) fn fake_client(
        answer: impl Fn(&str, &Value) -> (u16, Value) + Send + Sync + 'static,
    ) -> (JiraClient, Requests) {
        let (http_client, requests) = fake_http(answer);
        let client = JiraClient {
            http_client,
            site: SITE.into(),
            api_url: SITE.into(),
            authorization: "Basic secret".into(),
            user: user("me"),
        };
        (client, requests)
    }

    fn user(id: &str) -> User {
        User {
            account_id: id.into(),
            name: "Maria".into(),
            avatar_url: None,
        }
    }

    fn user_json(id: &str) -> Value {
        json!({
            "accountId": id, "displayName": "Maria", "active": true, "accountType": "atlassian",
        })
    }

    fn summary_json(key: &str) -> Value {
        json!({ "key": key, "fields": {
            "summary": "Free shipping", "updated": "2026-12-18T16:35:01.123+0530",
            "status": { "name": "QA", "statusCategory": { "key": "indeterminate" } },
            "issuetype": { "name": "Bug", "subtask": false },
            "priority": { "name": "P1" }, "assignee": null,
            "parent": { "key": "SHOP-98", "fields": { "summary": "Checkout" } },
        } })
    }

    fn field(kind: FieldKind) -> Field {
        Field {
            id: "customfield_1".into(),
            name: "Detail".into(),
            kind,
            value: FieldValue::Empty,
            can_edit: true,
            is_required: false,
        }
    }

    pub(crate) fn sent_urls(requests: &Requests) -> Vec<String> {
        requests
            .lock()
            .expect("requests should not be poisoned")
            .iter()
            .map(|request| request.url.clone())
            .collect()
    }

    fn jql(query: IssueQuery) -> String {
        query_jql(&query, &Criteria::default())
            .expect("the query should be valid")
            .unwrap_or_default()
    }

    fn search(text: &str) -> IssueQuery {
        IssueQuery::Search {
            text: text.into(),
            project: None,
        }
    }

    #[test]
    fn test_parse_site() {
        for address in [
            "example.atlassian.net",
            " https://example.atlassian.net/ ",
            "https://example.atlassian.net/browse/SHOP-1?a=b#c",
        ] {
            let site = parse_site(address).expect("the address should be valid");
            assert_eq!(site, SITE, "{address}");
        }
        for address in [
            "",
            "example",
            "http://example.atlassian.net",
            "sam@example.atlassian.net",
            "https://sam:secret@example.atlassian.net",
            "file:///etc/hosts",
        ] {
            assert!(parse_site(address).is_err(), "{address}");
        }
    }

    #[test]
    fn test_parse_time() {
        let expected = parse_time("2026-12-18T11:05:01.123Z");
        assert!(expected.is_some());
        assert_eq!(parse_time("2026-12-18T16:35:01.123+0530"), expected);
        assert_eq!(parse_time("2026-12-18T16:35:01.123+05:30"), expected);
        assert_eq!(parse_time("2026-12-18"), None);
        assert_eq!(parse_time("é"), None);
    }

    #[test]
    fn test_jql() {
        assert_eq!(
            jql(IssueQuery::Mine {
                project: Some("SHOP\" OR \\".into())
            }),
            "assignee = currentUser() AND \
             (statusCategory != Done OR statusCategoryChangedDate >= -14d) \
             AND project = \"SHOP\\\" OR \\\\\" ORDER BY updated DESC"
        );
        assert_eq!(
            jql(IssueQuery::Sprint { project: None }),
            "sprint in openSprints() ORDER BY updated DESC"
        );
        assert_eq!(
            jql(IssueQuery::Filter("10000".into())),
            "filter = 10000 ORDER BY updated DESC"
        );
        assert!(query_jql(&IssueQuery::Filter("1 OR 1".into()), &Criteria::default()).is_err());
        assert_eq!(
            jql(search("Free-shipping AND \"café\" (mobile)")),
            "text ~ \"free shipping and café mobile\" ORDER BY updated DESC"
        );
        assert_eq!(jql(search("?!")), "");

        let mut criteria = Criteria::default();
        criteria.toggle(
            Criterion::Epic,
            Choice {
                id: "SHOP-98".into(),
                name: "Checkout".into(),
            },
        );
        assert_eq!(
            query_jql(&IssueQuery::Sprint { project: None }, &criteria)
                .expect("the query should be valid")
                .as_deref(),
            Some("sprint in openSprints() AND parent in (\"SHOP-98\") ORDER BY updated DESC")
        );
        assert!(!search("status = Done").can_be_narrowed());

        for text in [
            "status = Done",
            "(\"Story Points\" >= 3)",
            "cf[10001] ~ x",
            "assignee in (currentUser())",
            "sprint not in openSprints()",
            "NOT resolution IS NOT EMPTY",
            "order by created",
        ] {
            assert_eq!(jql(search(text)), text);
        }
        for text in ["error in checkout", "login is not working", "free shipping"] {
            assert!(!is_jql(text), "{text}");
        }
    }

    #[test]
    fn test_issue_key() {
        assert_eq!(issue_key(" shop-12 ").as_deref(), Some("SHOP-12"));
        for text in [
            "shop",
            "shop-",
            "shop-1a",
            "1-2",
            "free shipping-1",
            "a-1-2",
        ] {
            assert_eq!(issue_key(text), None, "{text}");
        }
    }

    #[test]
    fn test_safe_file_name() {
        for (name, expected) in [
            ("report.pdf", "report.pdf"),
            ("../../.ssh/config", "config"),
            ("C:\\files\\a:b.txt", "a_b.txt"),
            ("..", "attachment"),
            ("folder/", "attachment"),
            ("a\u{202e}fdp.app", "a_fdp.app"),
        ] {
            assert_eq!(safe_file_name(name), expected);
        }
        let long_name = safe_file_name(&format!("{}.png", "é".repeat(300)));
        assert!(long_name.len() <= MAX_FILE_NAME_LENGTH && long_name.ends_with("é.png"));
    }

    #[test]
    fn test_field_json() {
        let choice = Choice {
            id: "7".into(),
            name: "Seven".into(),
        };
        for (kind, value, expected) in [
            (
                FieldKind::Text,
                FieldValue::Text("Hello".into()),
                json!("Hello"),
            ),
            (FieldKind::Number, FieldValue::Number(3.0), json!(3.0)),
            (
                FieldKind::Date,
                FieldValue::Date("2026-12-31".into()),
                json!("2026-12-31"),
            ),
            (
                FieldKind::User,
                FieldValue::User(user("sam")),
                json!({ "accountId": "sam" }),
            ),
            (
                FieldKind::Choice(Vec::new()),
                FieldValue::Choice(choice.clone()),
                json!({ "id": "7" }),
            ),
            (
                FieldKind::Choices(Vec::new()),
                FieldValue::Choices(vec![choice.clone()]),
                json!([{ "id": "7" }]),
            ),
            (
                FieldKind::Labels,
                FieldValue::Labels(vec!["cart".into()]),
                json!(["cart"]),
            ),
            (FieldKind::Sprint, FieldValue::Choice(choice), json!(7)),
            (FieldKind::Labels, FieldValue::Empty, json!([])),
            (FieldKind::Sprint, FieldValue::Empty, Value::Null),
        ] {
            let json = field_json(&field(kind), &value).expect("the value should be accepted");
            assert_eq!(json, expected);
        }

        let assignee = Field {
            id: "assignee".into(),
            ..field(FieldKind::User)
        };
        let json = field_json(&assignee, &FieldValue::User(user("sam"))).ok();
        assert_eq!(json, Some(json!({ "id": "sam" })));

        for (field, value) in [
            (field(FieldKind::Number), FieldValue::Text("3".into())),
            (field(FieldKind::Number), FieldValue::Number(f64::NAN)),
            (field(FieldKind::Date), FieldValue::Date("31/12".into())),
            (field(FieldKind::Other), FieldValue::Text("x".into())),
            (
                Field {
                    is_required: true,
                    ..field(FieldKind::Text)
                },
                FieldValue::Empty,
            ),
            (
                Field {
                    can_edit: false,
                    ..field(FieldKind::Text)
                },
                FieldValue::Empty,
            ),
        ] {
            assert!(field_json(&field, &value).is_err(), "{field:?} {value:?}");
        }
    }

    #[gpui::test]
    async fn test_connect_falls_back_to_the_gateway(_: &mut TestAppContext) {
        let (http_client, requests) = fake_http(|url, _| {
            if url.ends_with("/_edge/tenant_info") {
                (200, json!({ "cloudId": "cloud-1" }))
            } else if url.contains("api.atlassian.com/ex/jira/cloud-1/") {
                (200, user_json("me"))
            } else {
                (401, json!({}))
            }
        });
        let client = JiraClient::connect(http_client, SITE.into(), "sam@example.com", "token")
            .await
            .expect("the gateway should accept the token");
        assert_eq!(client.user(), &user("me"));
        assert_eq!(client.api_url, "https://api.atlassian.com/ex/jira/cloud-1");
        assert_eq!(
            client.issue_url("SHOP-1"),
            "https://example.atlassian.net/browse/SHOP-1"
        );

        let requests = requests.lock().expect("requests should not be poisoned");
        let authorizations: Vec<_> = requests
            .iter()
            .map(|request| request.authorization.as_deref())
            .collect();
        let expected = format!("Basic {}", BASE64_STANDARD.encode("sam@example.com:token"));
        assert_eq!(
            authorizations,
            [Some(expected.as_str()), None, Some(expected.as_str())]
        );
    }

    #[gpui::test]
    async fn test_connect_explains_failures(_: &mut TestAppContext) {
        for (status, response, expected) in [
            (401, json!({}), "does not accept this email"),
            (
                401,
                json!({ "message": "Unauthorized; scope does not match" }),
                "lacks the scopes",
            ),
            (404, json!({}), "no Jira site"),
            (200, json!("<html>"), "no Jira site"),
        ] {
            let (http_client, _) = fake_http(move |url, _| {
                if url.ends_with("/_edge/tenant_info") {
                    (200, json!({ "cloudId": "cloud-1" }))
                } else {
                    (status, response.clone())
                }
            });
            let error = JiraClient::connect(http_client, SITE.into(), "sam", "secret-token")
                .await
                .err()
                .expect("connecting should fail");
            let message = format!("{error:?}");
            assert!(message.contains(expected), "{message}");
            assert!(!message.contains("secret-token"), "{message}");
        }
    }

    #[gpui::test]
    async fn test_errors_are_told_apart(_: &mut TestAppContext) {
        for (status, response, expected) in [
            (401, json!({}), "no longer accepts"),
            (403, json!({}), "does not have permission"),
            (404, json!({}), "can't find this"),
            (429, json!({}), "request limit"),
            (503, json!({}), "has a problem"),
            (
                400,
                json!({ "errorMessages": ["Bad JQL."], "errors": { "x": "Wrong field" } }),
                "Jira refused this: Bad JQL. Wrong field",
            ),
        ] {
            let (client, _) = fake_client(move |_, _| (status, response.clone()));
            let error = client
                .list(&IssueQuery::Sprint { project: None }, &Criteria::default())
                .await
                .expect_err("the request should fail");
            assert!(error.to_string().contains(expected), "{error:#}");
        }

        let client = JiraClient {
            http_client: FakeHttpClient::create(|_| async { Err(anyhow!("offline")) }),
            ..fake_client(|_, _| (200, Value::Null)).0
        };
        let error = client
            .favorite_filters()
            .await
            .expect_err("the request should fail");
        assert_eq!(error.to_string(), "could not reach Jira");
    }

    #[gpui::test]
    async fn test_list_follows_pages(_: &mut TestAppContext) {
        let (client, requests) = fake_client(|_, body| match body["nextPageToken"].as_str() {
            None => (
                200,
                json!({ "issues": [summary_json("SHOP-1")], "nextPageToken": "two" }),
            ),
            Some(_) => (
                200,
                json!({ "issues": [summary_json("SHOP-2")], "isLast": true }),
            ),
        });
        let list = client
            .list(&IssueQuery::Mine { project: None }, &Criteria::default())
            .await
            .expect("the list should load");
        assert!(!list.has_more);
        let keys: Vec<_> = list.issues.iter().map(|issue| issue.key.as_str()).collect();
        assert_eq!(keys, ["SHOP-1", "SHOP-2"]);
        let issue = list.issues.first().expect("there should be an issue");
        assert_eq!(issue.status.category, StatusCategory::InProgress);
        assert_eq!(issue.priority.as_deref(), Some("P1"));
        assert_eq!(issue.assignee, None);
        let parent = issue.parent.as_ref().expect("there should be a parent");
        assert_eq!((&*parent.key, &*parent.summary), ("SHOP-98", "Checkout"));

        let requests = requests.lock().expect("requests should not be poisoned");
        let sizes: Vec<_> = requests
            .iter()
            .map(|request| &request.body["maxResults"])
            .collect();
        assert_eq!(sizes, [&json!(100), &json!(99)]);
    }

    #[gpui::test]
    async fn test_empty_list_of_a_revoked_token_is_an_error(_: &mut TestAppContext) {
        let (client, _) = fake_client(|url, _| {
            if url.contains("/myself") {
                (401, json!({}))
            } else {
                (200, json!({ "issues": [], "isLast": true }))
            }
        });
        let result = client
            .list(&IssueQuery::Mine { project: None }, &Criteria::default())
            .await;
        assert!(result.is_err());
    }

    #[gpui::test]
    async fn test_search_for_a_key(_: &mut TestAppContext) {
        let (client, requests) = fake_client(|url, _| {
            if url.contains("/issue/SHOP-1?") {
                (200, summary_json("SHOP-1"))
            } else if url.contains("/issue/") {
                (404, json!({}))
            } else {
                (200, json!({ "issues": [summary_json("SHOP-9")] }))
            }
        });
        let list = client
            .list(&search("shop-1"), &Criteria::default())
            .await
            .expect("the issue should be found");
        assert_eq!(list.issues.len(), 1);
        assert_eq!(sent_urls(&requests).len(), 1);

        client
            .list(&search("utf-8"), &Criteria::default())
            .await
            .expect("the search should succeed");
        let requests = requests.lock().expect("requests should not be poisoned");
        let last = requests.last().expect("there should be a request");
        assert_eq!(last.body["jql"], "text ~ \"utf 8\" ORDER BY updated DESC");
    }

    fn issue_json() -> Value {
        let option = |id: &str, value: &str| json!({ "id": id, "value": value });
        let meta = |name: &str, operations: Value| {
            json!({
                "name": name, "required": false, "operations": operations,
                "schema": { "type": "string" },
            })
        };
        let mut severity = meta("Severity", json!(["set"]));
        severity["allowedValues"] = json!([option("1", "High"), option("2", "Low")]);
        let mut issue = summary_json("SHOP-1");
        let fields = json!({
            "project": { "key": "SHOP", "name": "Shop" },
            "created": "2026-12-01T10:00:00.000+0000",
            "description": { "type": "doc", "version": 1, "content": [] },
            "parent": summary_json("SHOP-0"),
            "subtasks": [summary_json("SHOP-2")],
            "issuelinks": [
                { "type": { "inward": "is blocked by", "outward": "blocks" },
                  "inwardIssue": { "key": "SHOP-3" } },
                { "type": { "inward": "is blocked by", "outward": "blocks" },
                  "outwardIssue": { "key": "SHOP-4" } },
            ],
            "attachment": [{ "id": 5, "filename": "a.png", "size": 12 }],
            "labels": ["cart"], "votes": { "votes": 0 }, "resolution": null,
            "customfield_1": [
                { "id": 1, "name": "Sprint 1", "state": "closed" },
                { "id": 2, "name": "Sprint 2", "state": "active" },
            ],
            "customfield_2": 3.0,
            "customfield_3": "0|i0001:",
            "customfield_4": user_json("qa"),
            "customfield_5": option("1", "High"),
            "customfield_6": [user_json("one"), user_json("two")],
            "customfield_7": null,
        });
        if let (Some(target), Some(fields)) = (issue["fields"].as_object_mut(), fields.as_object())
        {
            target.extend(fields.clone());
        }
        let custom = |kind: &str, custom: &str| json!({ "type": kind, "custom": custom });
        issue["names"] = json!({
            "assignee": "Assignee", "priority": "Priority", "labels": "Labels", "votes": "Votes",
            "customfield_1": "Sprint", "customfield_2": "Story Points", "customfield_3": "Rank",
            "customfield_4": "QA Assignee", "customfield_5": "Severity",
            "customfield_6": "Approvers", "customfield_7": "Unused",
        });
        issue["schema"] = json!({
            "assignee": { "type": "user", "system": "assignee" },
            "priority": { "type": "priority", "system": "priority" },
            "labels": { "type": "array", "items": "string", "system": "labels" },
            "votes": { "type": "votes", "system": "votes" },
            "customfield_1": {
                "type": "array", "items": "json",
                "custom": "com.pyxis.greenhopper.jira:gh-sprint",
            },
            "customfield_2":
                custom("number", "com.atlassian.jira.plugin.system.customfieldtypes:float"),
            "customfield_3": custom("any", "com.pyxis.greenhopper.jira:gh-lexo-rank"),
            "customfield_4":
                custom("user", "com.atlassian.jira.plugin.system.customfieldtypes:userpicker"),
            "customfield_5":
                custom("option", "com.atlassian.jira.plugin.system.customfieldtypes:select"),
            "customfield_6": {
                "type": "array", "items": "user",
                "custom": "com.atlassian.jira.plugin.system.customfieldtypes:multiuserpicker",
            },
            "customfield_7": custom("number", "example:number"),
        });
        issue["editmeta"] = json!({ "fields": {
            "summary": meta("Summary", json!(["set"])),
            "assignee": meta("Assignee", json!(["set"])),
            "labels": meta("Labels", json!(["add", "set", "remove"])),
            "customfield_4": meta("QA Assignee", json!(["set"])),
            "customfield_5": severity,
            "customfield_6": meta("Approvers", json!(["add", "set"])),
        } });
        issue
    }

    pub(crate) fn answer_load(url: &str) -> (u16, Value) {
        let comment = |id: &str, author: Value, updated: &str| {
            json!({
                "id": id, "author": author, "body": { "type": "doc", "version": 1, "content": [] },
                "created": "2026-12-02T10:00:00.000+0000", "updated": updated,
            })
        };
        let response = if url.contains("/transitions?") {
            json!({ "transitions": [{
                "id": "31", "name": "Finish",
                "to": { "name": "Shipped", "statusCategory": { "key": "done" } },
                "fields": {
                    "resolution": { "name": "Resolution", "required": true },
                    "labels": { "name": "Labels", "required": true },
                    "customfield_9": {
                        "name": "Team", "required": true, "hasDefaultValue": true,
                    },
                    "customfield_7": { "name": "Unused", "required": false },
                },
            }] })
        } else if url.contains("/comment?") && url.contains("startAt=0&") {
            json!({ "total": 2, "comments": [
                comment("1", user_json("me"), "2026-12-02T10:00:00.000+0000"),
            ] })
        } else if url.contains("/comment?") {
            json!({ "total": 2, "comments": [
                comment("2", Value::Null, "2026-12-03T10:00:00.000+0000"),
            ] })
        } else if url.contains("/changelog?") {
            json!({ "isLast": true, "values": [
                { "created": "2026-12-02T10:00:00.000+0000", "author": user_json("me"), "items": [
                    { "field": "Rank", "fromString": "", "toString": "Ranked higher" },
                    { "field": "status", "fromString": "To Do", "toString": "QA" },
                ] },
                { "created": "2026-12-04T10:00:00.000+0000", "items": [
                    { "field": "labels", "fromString": "", "toString": "cart" },
                ] },
            ] })
        } else {
            issue_json()
        };
        (200, response)
    }

    #[gpui::test]
    async fn test_load(_: &mut TestAppContext) {
        let (client, _) = fake_client(|url, _| answer_load(url));
        let issue = client.load("SHOP-1").await.expect("the issue should load");

        assert_eq!(issue.project.key, "SHOP");
        assert!(issue.can_edit_summary && !issue.can_edit_description);
        assert_eq!(issue.parent.map(|parent| parent.key), Some("SHOP-0".into()));
        assert_eq!(issue.subtasks.len(), 1);
        let links: Vec<_> = issue
            .links
            .iter()
            .map(|link| (link.relation.as_str(), link.issue.key.as_str()))
            .collect();
        assert_eq!(links, [("is blocked by", "SHOP-3"), ("blocks", "SHOP-4")]);
        assert_eq!(
            issue.attachments,
            [Attachment {
                id: "5".into(),
                name: "a.png".into(),
                size: 12,
                mime_type: None,
            }]
        );

        let fields: Vec<_> = issue
            .fields
            .iter()
            .map(|field| (field.name.as_str(), field.can_edit))
            .collect();
        assert_eq!(
            fields,
            [
                ("Assignee", true),
                ("Priority", false),
                ("Sprint", false),
                ("Story Points", false),
                ("Labels", true),
                ("Approvers", false),
                ("QA Assignee", true),
                ("Severity", true),
            ]
        );
        let value = |name: &str| {
            issue
                .fields
                .iter()
                .find(|field| field.name == name)
                .map(|field| field.value.clone())
        };
        assert_eq!(
            value("Sprint"),
            Some(FieldValue::Choice(Choice {
                id: "2".into(),
                name: "Sprint 2".into(),
            }))
        );
        assert_eq!(value("QA Assignee"), Some(FieldValue::User(user("qa"))));
        assert_eq!(
            value("Approvers"),
            Some(FieldValue::Text("Maria, Maria".into()))
        );

        let transition = issue
            .transitions
            .first()
            .expect("there should be a transition");
        assert_eq!(transition.to.category, StatusCategory::Done);
        assert_eq!(transition.missing_fields, ["Resolution"]);

        let comments: Vec<_> = issue
            .comments
            .iter()
            .map(|comment| {
                (
                    comment.author.name.as_str(),
                    comment.is_mine,
                    comment.is_edited,
                )
            })
            .collect();
        assert_eq!(
            comments,
            [("Maria", true, false), (DELETED_ACCOUNT, false, true)]
        );
        let history: Vec<_> = issue
            .history
            .iter()
            .map(|change| (change.field.as_str(), change.from.as_deref()))
            .collect();
        assert_eq!(history, [("labels", None), ("status", Some("To Do"))]);
    }

    #[gpui::test]
    async fn test_load_without_history(_: &mut TestAppContext) {
        let (client, _) = fake_client(|url, _| {
            if url.contains("/changelog?") {
                (500, json!({}))
            } else {
                answer_load(url)
            }
        });
        let issue = client.load("SHOP-1").await.expect("the issue should load");
        assert!(issue.history.is_empty());
        assert!(client.load("..").await.is_err());
    }

    #[gpui::test]
    async fn test_editing_a_comment_keeps_its_restriction(_: &mut TestAppContext) {
        let visibility = json!({ "type": "role", "value": "Administrators" });
        let (client, requests) = fake_client({
            let visibility = visibility.clone();
            move |_, _| (200, json!({ "id": "1", "visibility": visibility }))
        });
        client
            .edit_comment("SHOP-1", "1", "Changed")
            .await
            .expect("the comment should be saved");
        let requests = requests.lock().expect("requests should not be poisoned");
        let last = requests.last().expect("there should be a request");
        assert!(last.url.starts_with("PUT "));
        assert_eq!(last.body["visibility"], visibility);
    }

    #[gpui::test]
    async fn test_find_users(_: &mut TestAppContext) {
        let (client, requests) = fake_client(|_, _| {
            (
                200,
                json!([
                    user_json("sam"),
                    { "accountId": "bot", "accountType": "app", "active": true },
                    { "accountId": "old", "accountType": "atlassian", "active": false },
                ]),
            )
        });
        let users = client
            .find_users("SHOP-1", "assignee", "a&b")
            .await
            .expect("the search should succeed");
        assert_eq!(users, [user("sam")]);
        client
            .find_users("SHOP-1", "customfield_1", "é")
            .await
            .expect("the search should succeed");
        let urls = sent_urls(&requests);
        assert!(
            urls[0].contains("/user/assignable/search?issueKey=SHOP-1&query=a%26b&"),
            "{urls:?}"
        );
        assert!(urls[1].contains("/user/search?query=%C3%A9&"), "{urls:?}");
    }

    #[gpui::test]
    async fn test_sprints(_: &mut TestAppContext) {
        let (client, requests) = fake_client(|url, _| {
            let sprint = |id: u64, state: &str| json!({ "id": id, "name": "S", "state": state });
            if url.contains("/board?") {
                let boards = json!([
                    { "id": 1, "type": "scrum" }, { "id": 2, "type": "simple" },
                    { "id": 3, "type": "kanban" }, { "id": 4 },
                ]);
                (200, json!({ "isLast": true, "values": boards }))
            } else if url.contains("/board/1/") {
                let sprints = json!([sprint(10, "active"), sprint(11, "future")]);
                (200, json!({ "isLast": true, "values": sprints }))
            } else if url.contains("/board/4/") {
                let sprints = json!([sprint(10, "active"), sprint(12, "active")]);
                (200, json!({ "isLast": true, "values": sprints }))
            } else {
                (
                    400,
                    json!({ "errorMessages": ["The board does not support sprints"] }),
                )
            }
        });
        let sprints = client
            .sprints("SHOP")
            .await
            .expect("the sprints should load");
        let ids: Vec<_> = sprints.iter().map(|sprint| sprint.id.as_str()).collect();
        assert_eq!(ids, ["10", "12", "11"]);
        assert!(
            !sent_urls(&requests)
                .iter()
                .any(|url| url.contains("/board/3/"))
        );
    }

    fn attachment(name: &str) -> Attachment {
        Attachment {
            id: "5".into(),
            name: name.to_string().into(),
            size: 9,
            mime_type: None,
        }
    }

    fn sent_authorizations(requests: &Requests) -> Vec<Option<String>> {
        requests
            .lock()
            .expect("requests should not be poisoned")
            .iter()
            .map(|request| request.authorization.clone())
            .collect()
    }

    #[test]
    fn test_attachment_kind() {
        let kind = |name: &str, mime_type: Option<&'static str>| {
            Attachment {
                mime_type: mime_type.map(Into::into),
                ..attachment(name)
            }
            .kind()
        };
        assert_eq!(kind("a.PNG", None), AttachmentKind::Image);
        assert_eq!(
            kind("a.mov", Some("application/octet-stream")),
            AttachmentKind::Video
        );
        assert_eq!(kind("scan", Some("image/heic")), AttachmentKind::Image);
        assert_eq!(kind("clip", Some("video/webm")), AttachmentKind::Video);
        assert_eq!(kind("notes.txt", Some("text/plain")), AttachmentKind::Other);
        assert_eq!(kind("png", None), AttachmentKind::Other);
        assert_eq!(kind("voice.ogg", Some("audio/ogg")), AttachmentKind::Other);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        assert_eq!(kind("call.mp3", None), AttachmentKind::Audio);
    }

    #[gpui::test]
    async fn test_download_keeps_the_token_at_jira(_: &mut TestAppContext) {
        let (client, requests) = fake_client(|url, _| {
            if url.contains("/attachment/content/5") {
                (303, json!({ "location": MEDIA_URL }))
            } else {
                (200, json!("content"))
            }
        });
        let mut attachment = attachment("../notes.txt");
        let progress = Mutex::new(Vec::new());
        let file = client
            .download(&attachment, |size| {
                progress
                    .lock()
                    .expect("progress should not be poisoned")
                    .push(size)
            })
            .await
            .expect("the download should succeed");
        let path = file.path().to_path_buf();
        assert_eq!(path.file_name(), Some("notes.txt".as_ref()));
        let content = std::fs::read_to_string(&path).expect("the file should exist");
        assert_eq!(content, "\"content\"");
        assert_eq!(
            progress
                .into_inner()
                .expect("progress should not be poisoned"),
            [9]
        );
        drop(file);
        assert!(!path.exists());

        assert_eq!(
            sent_authorizations(&requests),
            [Some("Basic secret".to_string()), None]
        );

        attachment.size = MAX_DOWNLOAD_SIZE + 1;
        let error = client
            .download(&attachment, |_| {})
            .await
            .err()
            .expect("the attachment is too large");
        assert!(error.to_string().contains("200 MB"));
    }

    #[gpui::test]
    async fn test_kept_downloads_stay(_: &mut TestAppContext) {
        let (client, _) = fake_client(|_, _| (200, json!("content")));
        let path = client
            .download(&attachment("notes.txt"), |_| {})
            .await
            .expect("the download should succeed")
            .keep();
        assert!(path.exists());
        let folder = path.parent().expect("the file should be in a folder");
        std::fs::remove_dir_all(folder).expect("the folder should be deletable");
    }

    #[gpui::test]
    async fn test_failed_downloads_hide_the_address(_: &mut TestAppContext) {
        let (client, _) = fake_client(|url, _| {
            if url.contains("/attachment/content/5") {
                (303, json!({ "location": MEDIA_URL }))
            } else {
                (403, json!({}))
            }
        });
        let error = client
            .download(&attachment("notes.txt"), |_| {})
            .await
            .err()
            .expect("the download should fail");
        assert!(!format!("{error:?}").contains("media-secret"));
    }

    #[gpui::test]
    async fn test_preview_keeps_the_token_at_jira(_: &mut TestAppContext) {
        let (client, requests) = fake_client(|url, _| {
            if url.contains("/attachment/thumbnail/5?") {
                (303, json!({ "location": MEDIA_URL }))
            } else {
                (200, json!("small"))
            }
        });
        let preview = client
            .preview(&attachment("a.png"))
            .await
            .expect("there should be a preview");
        assert_eq!(preview, b"\"small\"");
        assert_eq!(
            sent_authorizations(&requests),
            [Some("Basic secret".to_string()), None]
        );
    }

    #[gpui::test]
    async fn test_preview_falls_back_to_small_images(_: &mut TestAppContext) {
        let (client, requests) = fake_client(|url, _| {
            if url.contains("/attachment/thumbnail/") {
                (404, json!({}))
            } else {
                (200, json!("original"))
            }
        });
        let mut image = attachment("a.png");
        let preview = client
            .preview(&image)
            .await
            .expect("the image should be its own preview");
        assert_eq!(preview, b"\"original\"");
        assert_eq!(sent_urls(&requests).len(), 2);

        image.size = MAX_ORIGINAL_PREVIEW_SIZE + 1;
        for attachment in [image, attachment("a.mp4")] {
            client
                .preview(&attachment)
                .await
                .expect_err("this should not be loaded as a preview");
        }
        assert_eq!(sent_urls(&requests).len(), 4);
    }

    #[gpui::test]
    async fn test_streaming_url_is_not_requested_or_shown(_: &mut TestAppContext) {
        let (client, requests) = fake_client(|url, _| {
            if url.contains("/attachment/content/5") {
                (302, json!({ "location": "/moved" }))
            } else {
                (303, json!({ "location": MEDIA_URL }))
            }
        });
        let url = client
            .streaming_url(&attachment("a.mp4"))
            .await
            .expect("there should be an address");
        assert_eq!(url.expose(), MEDIA_URL);
        assert!(!format!("{url:?}").contains("media-secret"));
        assert_eq!(
            sent_urls(&requests),
            [
                format!("GET {SITE}/rest/api/3/attachment/content/5"),
                format!("GET {SITE}/moved"),
            ]
        );
    }

    #[gpui::test]
    async fn test_no_streaming_url_without_an_encrypted_redirect(_: &mut TestAppContext) {
        for answer in [
            (200, json!("content")),
            (303, json!({ "location": "http://media.test/1" })),
            (404, json!({})),
        ] {
            let (client, _) = fake_client(move |_, _| answer.clone());
            client
                .streaming_url(&attachment("a.mp4"))
                .await
                .expect_err("there should be no address");
        }
    }
}
