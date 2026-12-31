//! A small client for the parts of GitHub that pull requests need.

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use collections::HashMap;
use futures::{AsyncReadExt as _, StreamExt as _, TryStreamExt as _, stream};
use gpui::{
    SharedString,
    http_client::{
        AsyncBody, HttpClient, HttpRequestExt as _, Method, Request, StatusCode, http::HeaderMap,
    },
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};
use time::OffsetDateTime;
use util::{ResultExt as _, command::new_command};

const API_URL: &str = "https://api.github.com";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const BLOBS_PER_REQUEST: usize = 20;
const CONCURRENT_REQUESTS: usize = 4;
/// What GitHub shows for accounts that were deleted.
const DELETED_ACCOUNT: &str = "ghost";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RepositoryName {
    pub owner: SharedString,
    pub name: SharedString,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullRequestState {
    Open,
    Draft,
    Merged,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckState {
    Pending,
    Passed,
    Failed,
    Skipped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewState {
    Pending,
    Commented,
    Approved,
    ChangesRequested,
    Dismissed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PullRequestSummary {
    pub number: u64,
    pub title: SharedString,
    pub author: SharedString,
    pub state: PullRequestState,
    pub head_ref: SharedString,
    /// The owner of the repository that the branch is in, which differs for forks.
    pub head_owner: Option<SharedString>,
    pub checks: Option<CheckState>,
    pub comment_count: usize,
    pub labels: Vec<SharedString>,
    /// Whether the signed in account was asked for a review, also through a team.
    pub awaits_my_review: bool,
    pub updated_at: OffsetDateTime,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PullRequestList {
    /// The login of the signed in account.
    pub viewer: SharedString,
    pub open: Vec<PullRequestSummary>,
    /// Whether the repository has more open pull requests than were loaded.
    pub has_more: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeStatus {
    /// GitHub is still working it out.
    Unknown,
    Ready,
    /// Reviews or checks that the repository requires are missing.
    Blocked,
    BehindBase,
    Conflicts,
    Draft,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub name: SharedString,
    pub state: CheckState,
    pub description: Option<SharedString>,
    pub url: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommitSummary {
    pub sha: SharedString,
    pub subject: SharedString,
    pub author: SharedString,
    pub committed_at: OffsetDateTime,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reviewer {
    /// The login, or the name of a team.
    pub name: SharedString,
    pub is_team: bool,
    /// `None` when the review was requested and has not been given yet.
    pub state: Option<ReviewState>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TimelineItem {
    Comment(IssueComment),
    Review {
        author: SharedString,
        state: ReviewState,
        body: SharedString,
        submitted_at: OffsetDateTime,
    },
    Commit(CommitSummary),
}

#[derive(Clone, Debug, PartialEq)]
pub struct IssueComment {
    /// The GraphQL node ID.
    pub id: SharedString,
    pub author: SharedString,
    pub body: SharedString,
    pub created_at: OffsetDateTime,
    pub can_edit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffSide {
    /// The base version: deleted lines.
    Left,
    /// The head version: added and unchanged lines.
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReviewComment {
    pub id: SharedString,
    pub author: SharedString,
    pub body: SharedString,
    pub created_at: OffsetDateTime,
    /// Part of the viewer's review that is not submitted yet.
    pub is_pending: bool,
    pub can_edit: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReviewThread {
    pub id: SharedString,
    pub path: SharedString,
    pub side: DiffSide,
    /// The one-based last line. `None` for comments on a whole file and for
    /// outdated threads, whose line no longer exists.
    pub line: Option<u32>,
    /// The one-based first line, when the thread is about several lines.
    pub start_line: Option<u32>,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub can_resolve: bool,
    pub can_reply: bool,
    pub comments: Vec<ReviewComment>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChange {
    Added,
    Deleted,
    Modified,
    Renamed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChangedFile {
    pub path: SharedString,
    pub previous_path: Option<SharedString>,
    pub change: FileChange,
    pub additions: u32,
    pub deletions: u32,
    pub is_viewed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PullRequest {
    /// The GraphQL node ID, which mutations take.
    pub id: SharedString,
    pub summary: PullRequestSummary,
    pub body: SharedString,
    pub url: SharedString,
    pub created_at: OffsetDateTime,
    pub base_ref: SharedString,
    pub base_sha: SharedString,
    pub head_sha: SharedString,
    pub additions: u32,
    pub deletions: u32,
    pub viewer: SharedString,
    pub viewer_can_update: bool,
    pub viewer_can_merge: bool,
    /// The viewer's review that is not submitted yet.
    pub pending_review: Option<SharedString>,
    pub assignees: Vec<SharedString>,
    pub reviewers: Vec<Reviewer>,
    pub commits: Vec<CommitSummary>,
    pub checks: Vec<Check>,
    /// Oldest first. Pending reviews are left out.
    pub timeline: Vec<TimelineItem>,
    pub threads: Vec<ReviewThread>,
    pub files: Vec<ChangedFile>,
    pub merge_status: MergeStatus,
    /// The methods the repository allows, with its default first.
    pub merge_methods: Vec<MergeMethod>,
    pub auto_merge_allowed: bool,
    pub auto_merge_enabled: bool,
    /// Whether the base branch merges through a queue.
    pub has_merge_queue: bool,
    pub is_in_merge_queue: bool,
}

/// Both versions of a file. `None` when the file doesn't exist on that side.
#[derive(Clone, Debug, PartialEq)]
pub enum FileContents {
    Text {
        base: Option<String>,
        head: Option<String>,
    },
    Binary,
    TooLarge,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewReviewThread {
    pub path: SharedString,
    pub side: DiffSide,
    pub line: u32,
    pub start_line: Option<u32>,
    pub body: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewVerdict {
    Comment,
    Approve,
    RequestChanges,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    Merged,
    Queued,
}

/// Signed in as one account, for one repository. Cheap to clone.
#[derive(Clone)]
pub struct GitHubClient {
    http_client: Arc<dyn HttpClient>,
    token: Arc<str>,
    repository: RepositoryName,
}

/// The repository on github.com that a remote URL points to.
pub fn parse_repository(remote_url: &str) -> Option<RepositoryName> {
    let remote_url = remote_url.trim();
    let path = match url::Url::parse(remote_url) {
        Ok(url) if url.host_str().is_some() => {
            if !url.host_str()?.eq_ignore_ascii_case("github.com") {
                return None;
            }
            url.path().to_string()
        }
        // The short form, such as `git@github.com:owner/repository`.
        _ => {
            let (host, path) = remote_url.split_once(':')?;
            let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
            if !host.eq_ignore_ascii_case("github.com") {
                return None;
            }
            path.to_string()
        }
    };
    let (owner, name) = path.trim_matches('/').split_once('/')?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    // Both become part of request URLs.
    let is_valid = |part: &str| {
        !matches!(part, "" | "." | "..")
            && part.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
            })
    };
    (is_valid(owner) && is_valid(name)).then(|| RepositoryName {
        owner: owner.to_string().into(),
        name: name.to_string().into(),
    })
}

const SUMMARY_FRAGMENT: &str = "
fragment Summary on PullRequest {
  number title state isDraft headRefName updatedAt totalCommentsCount
  author { login }
  headRepositoryOwner { login }
  labels(first: 20) { nodes { name } }
  statusCheckRollup { state }
}";

const LIST_QUERY: &str = "
query($owner: String!, $name: String!, $awaiting: String!, $mine: String!) {
  viewer { login }
  repository(owner: $owner, name: $name) {
    pullRequests(states: OPEN, first: 50, orderBy: {field: UPDATED_AT, direction: DESC}) {
      totalCount
      nodes { ...Summary }
    }
  }
  awaiting: search(query: $awaiting, type: ISSUE, first: 50) { nodes { ...Summary } }
  mine: search(query: $mine, type: ISSUE, first: 50) { nodes { ...Summary } }
}";

const PULL_REQUEST_QUERY: &str = "
query($owner: String!, $name: String!, $number: Int!) {
  viewer { login }
  repository(owner: $owner, name: $name) {
    viewerPermission viewerDefaultMergeMethod autoMergeAllowed
    mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed
    pullRequest(number: $number) {
      ...Summary
      id body url createdAt baseRefName baseRefOid headRefOid additions deletions
      viewerCanUpdate mergeable mergeStateStatus isMergeQueueEnabled isInMergeQueue
      autoMergeRequest { enabledAt }
      pendingReviews: reviews(states: PENDING, first: 10) { nodes { id viewerDidAuthor } }
      assignees(first: 50) { nodes { login } }
      reviewRequests(first: 100) {
        nodes {
          requestedReviewer {
            __typename
            ... on User { login }
            ... on Bot { login }
            ... on Mannequin { login }
            ... on Team { name }
            ... on EnterpriseTeam { name }
          }
        }
      }
      latestOpinionatedReviews(first: 100) { nodes { state author { login } } }
      latestReviews(first: 100) { nodes { state author { login } } }
    }
  }
}";

const COMMITS_QUERY: &str = "
query($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      connection: commits(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes { commit { oid messageHeadline committedDate author { name user { login } } } }
      }
    }
  }
}";

const CHECKS_QUERY: &str = "
query($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      statusCheckRollup {
        connection: contexts(first: 100, after: $after) {
          pageInfo { hasNextPage endCursor }
          nodes {
            __typename
            ... on CheckRun { name status conclusion title detailsUrl }
            ... on StatusContext { context state description targetUrl }
          }
        }
      }
    }
  }
}";

const TIMELINE_QUERY: &str = "
query($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      connection: timelineItems(
        first: 100, after: $after,
        itemTypes: [ISSUE_COMMENT, PULL_REQUEST_REVIEW, PULL_REQUEST_COMMIT]
      ) {
        pageInfo { hasNextPage endCursor }
        nodes {
          __typename
          ... on IssueComment { id body createdAt viewerCanUpdate author { login } }
          ... on PullRequestReview { reviewState: state body createdAt submittedAt author { login } }
          ... on PullRequestCommit {
            commit { oid messageHeadline committedDate author { name user { login } } }
          }
        }
      }
    }
  }
}";

const FILES_QUERY: &str = "
query($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      connection: files(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes { path changeType additions deletions viewerViewedState }
      }
    }
  }
}";

const THREADS_QUERY: &str = "
query($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      connection: reviewThreads(first: 50, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes {
          id path diffSide startDiffSide line startLine isResolved isOutdated
          viewerCanResolve viewerCanUnresolve viewerCanReply
          comments(first: 50) {
            pageInfo { hasNextPage endCursor }
            nodes { id body createdAt state viewerCanUpdate author { login } }
          }
        }
      }
    }
  }
}";

const THREAD_COMMENTS_QUERY: &str = "
query($id: ID!, $after: String) {
  node(id: $id) {
    ... on PullRequestReviewThread {
      connection: comments(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes { id body createdAt state viewerCanUpdate author { login } }
      }
    }
  }
}";

const THREAD_TARGET_QUERY: &str = "
query($id: ID!) {
  node(id: $id) {
    ... on PullRequestReviewThread {
      pullRequest { number }
      comments(first: 1) { nodes { fullDatabaseId } }
    }
  }
}";

#[derive(Deserialize)]
struct Actor {
    login: String,
}

fn login(actor: Option<Actor>) -> SharedString {
    actor
        .map_or_else(|| DELETED_ACCOUNT.to_string(), |actor| actor.login)
        .into()
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Option<Vec<Option<T>>>,
}

impl<T> Nodes<T> {
    fn into_items(self) -> impl Iterator<Item = T> {
        self.nodes.unwrap_or_default().into_iter().flatten()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page<T> {
    page_info: PageInfo,
    nodes: Option<Vec<Option<T>>>,
}

#[derive(Deserialize)]
struct NameNode {
    name: String,
}

#[derive(Deserialize)]
struct RollupNode {
    state: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SummaryNode {
    number: u64,
    title: String,
    state: String,
    is_draft: bool,
    head_ref_name: String,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
    total_comments_count: Option<usize>,
    author: Option<Actor>,
    head_repository_owner: Option<Actor>,
    labels: Option<Nodes<NameNode>>,
    status_check_rollup: Option<RollupNode>,
}

impl SummaryNode {
    fn into_summary(self, awaits_my_review: bool) -> PullRequestSummary {
        PullRequestSummary {
            number: self.number,
            title: self.title.into(),
            author: login(self.author),
            state: match self.state.as_str() {
                "MERGED" => PullRequestState::Merged,
                "CLOSED" => PullRequestState::Closed,
                _ if self.is_draft => PullRequestState::Draft,
                _ => PullRequestState::Open,
            },
            head_ref: self.head_ref_name.into(),
            head_owner: self.head_repository_owner.map(|owner| owner.login.into()),
            checks: self
                .status_check_rollup
                .map(|rollup| status_state(&rollup.state)),
            comment_count: self.total_comments_count.unwrap_or_default(),
            labels: self
                .labels
                .into_iter()
                .flat_map(Nodes::into_items)
                .map(|label| label.name.into())
                .collect(),
            awaits_my_review,
            updated_at: self.updated_at,
        }
    }
}

fn status_state(state: &str) -> CheckState {
    match state {
        "SUCCESS" => CheckState::Passed,
        "ERROR" | "FAILURE" => CheckState::Failed,
        _ => CheckState::Pending,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListData {
    viewer: Actor,
    repository: ListRepository,
    awaiting: Nodes<SummaryNode>,
    mine: Nodes<SummaryNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListRepository {
    pull_requests: ListPullRequests,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListPullRequests {
    total_count: usize,
    #[serde(flatten)]
    nodes: Nodes<SummaryNode>,
}

#[derive(Deserialize)]
struct PullRequestData {
    viewer: Actor,
    repository: RepositoryNode,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepositoryNode {
    viewer_permission: Option<String>,
    viewer_default_merge_method: String,
    auto_merge_allowed: bool,
    merge_commit_allowed: bool,
    squash_merge_allowed: bool,
    rebase_merge_allowed: bool,
    pull_request: PullRequestNode,
}

impl RepositoryNode {
    fn merge_methods(&self) -> Vec<MergeMethod> {
        let mut methods: Vec<MergeMethod> = [
            (self.merge_commit_allowed, MergeMethod::Merge),
            (self.squash_merge_allowed, MergeMethod::Squash),
            (self.rebase_merge_allowed, MergeMethod::Rebase),
        ]
        .into_iter()
        .filter_map(|(allowed, method)| allowed.then_some(method))
        .collect();
        methods.sort_by_key(|method| method.graphql_name() != self.viewer_default_merge_method);
        methods
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequestNode {
    #[serde(flatten)]
    summary: SummaryNode,
    id: String,
    body: String,
    url: String,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    base_ref_name: String,
    base_ref_oid: String,
    head_ref_oid: String,
    additions: u32,
    deletions: u32,
    viewer_can_update: bool,
    mergeable: String,
    merge_state_status: String,
    is_merge_queue_enabled: bool,
    is_in_merge_queue: bool,
    auto_merge_request: Option<Value>,
    pending_reviews: Option<Nodes<PendingReviewNode>>,
    assignees: Nodes<Actor>,
    review_requests: Option<Nodes<ReviewRequestNode>>,
    latest_opinionated_reviews: Option<Nodes<LatestReviewNode>>,
    latest_reviews: Option<Nodes<LatestReviewNode>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingReviewNode {
    id: String,
    viewer_did_author: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewRequestNode {
    requested_reviewer: Option<RequestedReviewerNode>,
}

#[derive(Deserialize)]
struct RequestedReviewerNode {
    login: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct LatestReviewNode {
    state: String,
    author: Option<Actor>,
}

fn merge_status(is_draft: bool, mergeable: &str, merge_state: &str) -> MergeStatus {
    if is_draft {
        return MergeStatus::Draft;
    }
    if mergeable == "CONFLICTING" {
        return MergeStatus::Conflicts;
    }
    match merge_state {
        "CLEAN" | "HAS_HOOKS" | "UNSTABLE" => MergeStatus::Ready,
        "DIRTY" => MergeStatus::Conflicts,
        "BLOCKED" => MergeStatus::Blocked,
        "BEHIND" => MergeStatus::BehindBase,
        _ => MergeStatus::Unknown,
    }
}

fn review_state(state: &str) -> ReviewState {
    match state {
        "APPROVED" => ReviewState::Approved,
        "CHANGES_REQUESTED" => ReviewState::ChangesRequested,
        "DISMISSED" => ReviewState::Dismissed,
        "PENDING" => ReviewState::Pending,
        _ => ReviewState::Commented,
    }
}

fn reviewers(
    author: &str,
    requests: Option<Nodes<ReviewRequestNode>>,
    opinionated: Option<Nodes<LatestReviewNode>>,
    latest: Option<Nodes<LatestReviewNode>>,
) -> Vec<Reviewer> {
    let requested = requests
        .into_iter()
        .flat_map(Nodes::into_items)
        .filter_map(|request| request.requested_reviewer)
        .filter_map(|reviewer| {
            let is_team = reviewer.login.is_none();
            Some(Reviewer {
                name: reviewer.login.or(reviewer.name)?.into(),
                is_team,
                state: None,
            })
        });
    // Later comments don't take back an approval, so opinions come first.
    let given = opinionated
        .into_iter()
        .chain(latest)
        .flat_map(Nodes::into_items)
        .map(|review| Reviewer {
            state: Some(review_state(&review.state)),
            is_team: false,
            name: login(review.author),
        })
        // Answering a thread counts as a review of one's own pull request.
        .filter(|reviewer| reviewer.name.as_ref() != author);

    let mut reviewers: Vec<Reviewer> = Vec::new();
    for reviewer in requested.chain(given) {
        let is_known = reviewers
            .iter()
            .any(|known| known.name == reviewer.name && known.is_team == reviewer.is_team);
        if !is_known {
            reviewers.push(reviewer);
        }
    }
    reviewers
}

#[derive(Deserialize)]
struct CommitItem {
    commit: CommitNode,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitNode {
    oid: String,
    message_headline: String,
    #[serde(with = "time::serde::rfc3339")]
    committed_date: OffsetDateTime,
    author: Option<CommitAuthor>,
}

#[derive(Deserialize)]
struct CommitAuthor {
    name: Option<String>,
    user: Option<Actor>,
}

impl From<CommitNode> for CommitSummary {
    fn from(commit: CommitNode) -> Self {
        let author = commit.author.and_then(|author| {
            author
                .user
                .map(|user| user.login)
                .or(author.name)
                .filter(|name| !name.is_empty())
        });
        Self {
            sha: commit.oid.into(),
            subject: commit.message_headline.into(),
            author: author.unwrap_or_else(|| DELETED_ACCOUNT.to_string()).into(),
            committed_at: commit.committed_date,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum CheckNode {
    #[serde(rename_all = "camelCase")]
    CheckRun {
        name: String,
        status: String,
        conclusion: Option<String>,
        title: Option<String>,
        details_url: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    StatusContext {
        context: String,
        state: String,
        description: Option<String>,
        target_url: Option<String>,
    },
}

impl From<CheckNode> for Check {
    fn from(node: CheckNode) -> Self {
        let optional =
            |text: Option<String>| text.filter(|text| !text.is_empty()).map(SharedString::from);
        match node {
            CheckNode::CheckRun {
                name,
                status,
                conclusion,
                title,
                details_url,
            } => Self {
                name: name.into(),
                state: match (status.as_str(), conclusion.as_deref()) {
                    ("COMPLETED", Some("SUCCESS")) => CheckState::Passed,
                    ("COMPLETED", Some("NEUTRAL" | "SKIPPED" | "STALE")) => CheckState::Skipped,
                    ("COMPLETED", _) => CheckState::Failed,
                    _ => CheckState::Pending,
                },
                description: optional(title),
                url: optional(details_url),
            },
            CheckNode::StatusContext {
                context,
                state,
                description,
                target_url,
            } => Self {
                name: context.into(),
                state: status_state(&state),
                description: optional(description),
                url: optional(target_url),
            },
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum TimelineNode {
    #[serde(rename_all = "camelCase")]
    IssueComment {
        id: String,
        body: String,
        #[serde(with = "time::serde::rfc3339")]
        created_at: OffsetDateTime,
        viewer_can_update: bool,
        author: Option<Actor>,
    },
    #[serde(rename_all = "camelCase")]
    PullRequestReview {
        review_state: String,
        body: String,
        #[serde(with = "time::serde::rfc3339")]
        created_at: OffsetDateTime,
        #[serde(default, with = "time::serde::rfc3339::option")]
        submitted_at: Option<OffsetDateTime>,
        author: Option<Actor>,
    },
    PullRequestCommit {
        commit: CommitNode,
    },
}

impl TimelineNode {
    fn into_item(self) -> Option<TimelineItem> {
        match self {
            Self::IssueComment {
                id,
                body,
                created_at,
                viewer_can_update,
                author,
            } => Some(TimelineItem::Comment(IssueComment {
                id: id.into(),
                author: login(author),
                body: body.into(),
                created_at,
                can_edit: viewer_can_update,
            })),
            Self::PullRequestReview {
                review_state: state,
                body,
                created_at,
                submitted_at,
                author,
            } => {
                let state = review_state(&state);
                (state != ReviewState::Pending).then(|| TimelineItem::Review {
                    author: login(author),
                    state,
                    body: body.into(),
                    submitted_at: submitted_at.unwrap_or(created_at),
                })
            }
            Self::PullRequestCommit { commit } => Some(TimelineItem::Commit(commit.into())),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileNode {
    path: String,
    change_type: String,
    additions: u32,
    deletions: u32,
    viewer_viewed_state: String,
}

#[derive(Deserialize)]
struct RestFile {
    filename: String,
    previous_filename: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadNode {
    id: String,
    path: String,
    diff_side: String,
    start_diff_side: Option<String>,
    line: Option<u32>,
    start_line: Option<u32>,
    is_resolved: bool,
    is_outdated: bool,
    viewer_can_resolve: bool,
    viewer_can_unresolve: bool,
    viewer_can_reply: bool,
    comments: Page<ThreadCommentNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadCommentNode {
    id: String,
    body: String,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    state: String,
    viewer_can_update: bool,
    author: Option<Actor>,
}

impl From<ThreadCommentNode> for ReviewComment {
    fn from(comment: ThreadCommentNode) -> Self {
        Self {
            id: comment.id.into(),
            author: login(comment.author),
            body: comment.body.into(),
            created_at: comment.created_at,
            is_pending: comment.state == "PENDING",
            can_edit: comment.viewer_can_update,
        }
    }
}

impl From<ThreadNode> for ReviewThread {
    fn from(thread: ThreadNode) -> Self {
        // A range that starts on the other side has no single span of lines.
        let same_side = thread
            .start_diff_side
            .as_ref()
            .is_none_or(|side| *side == thread.diff_side);
        let line = thread.line.filter(|_| !thread.is_outdated);
        Self {
            id: thread.id.into(),
            path: thread.path.into(),
            side: if thread.diff_side == "LEFT" {
                DiffSide::Left
            } else {
                DiffSide::Right
            },
            line,
            start_line: thread
                .start_line
                .filter(|start| same_side && line.is_some_and(|line| *start < line)),
            is_resolved: thread.is_resolved,
            is_outdated: thread.is_outdated,
            can_resolve: if thread.is_resolved {
                thread.viewer_can_unresolve
            } else {
                thread.viewer_can_resolve
            },
            can_reply: thread.viewer_can_reply,
            comments: thread
                .comments
                .nodes
                .unwrap_or_default()
                .into_iter()
                .flatten()
                .map(ReviewComment::from)
                .collect(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BlobNode {
    #[serde(rename = "__typename")]
    kind: String,
    text: Option<String>,
    is_binary: Option<bool>,
    #[serde(default)]
    is_truncated: bool,
    #[serde(default)]
    byte_size: u64,
}

enum Blob {
    Text(String),
    Binary,
    TooLarge,
}

impl From<Option<BlobNode>> for Blob {
    fn from(node: Option<BlobNode>) -> Self {
        match node {
            Some(blob) if blob.kind == "Blob" && blob.is_binary != Some(true) => {
                if blob.is_truncated {
                    return Self::TooLarge;
                }
                match blob.text {
                    Some(text) => Self::Text(text),
                    None if blob.byte_size == 0 => Self::Text(String::new()),
                    None => Self::Binary,
                }
            }
            // Submodules have no contents either.
            _ => Self::Binary,
        }
    }
}

impl MergeMethod {
    fn graphql_name(self) -> &'static str {
        match self {
            Self::Merge => "MERGE",
            Self::Squash => "SQUASH",
            Self::Rebase => "REBASE",
        }
    }

    fn rest_name(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        }
    }
}

impl DiffSide {
    fn api_name(self) -> &'static str {
        match self {
            Self::Left => "LEFT",
            Self::Right => "RIGHT",
        }
    }
}

impl ReviewVerdict {
    fn api_name(self) -> &'static str {
        match self {
            Self::Comment => "COMMENT",
            Self::Approve => "APPROVE",
            Self::RequestChanges => "REQUEST_CHANGES",
        }
    }
}

#[derive(Deserialize)]
struct GraphqlResponse {
    data: Option<Value>,
    #[serde(default)]
    errors: Vec<GraphqlError>,
}

#[derive(Deserialize)]
struct GraphqlError {
    #[serde(rename = "type")]
    kind: Option<String>,
    message: String,
    #[serde(default)]
    path: Vec<Value>,
    #[serde(default)]
    extensions: Value,
}

impl GraphqlError {
    fn describe(&self) -> String {
        let is_saml = self
            .extensions
            .get("saml_failure")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        match self.kind.as_deref() {
            _ if is_saml || self.message.contains("SAML") => SSO_MESSAGE.to_string(),
            Some("RATE_LIMITED" | "RATE_LIMIT") => RATE_LIMIT_MESSAGE.to_string(),
            Some("INSUFFICIENT_SCOPES") => format!(
                "The GitHub sign-in is missing a permission. Run `gh auth refresh`. {}",
                self.message
            ),
            Some("FORBIDDEN") => format!("GitHub does not allow this: {}", self.message),
            _ => self.message.clone(),
        }
    }

    /// Whether only a detail inside of the pull request is hidden from the account.
    fn hides_a_detail(&self) -> bool {
        self.kind.as_deref() == Some("FORBIDDEN") && self.path.len() > 2
    }
}

const SSO_MESSAGE: &str = "This organization needs single sign-on. \
     Run `gh auth refresh` and authorize the organization in the browser";
const RATE_LIMIT_MESSAGE: &str = "GitHub's request limit is used up. Try again in a while";

struct RestResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl RestResponse {
    fn message(&self) -> String {
        #[derive(Deserialize)]
        struct Failure {
            message: String,
            #[serde(default)]
            errors: Vec<Value>,
        }

        let Ok(failure) = serde_json::from_slice::<Failure>(&self.body) else {
            return String::new();
        };
        let details: Vec<&str> = failure
            .errors
            .iter()
            .filter_map(|error| {
                error
                    .as_str()
                    .or_else(|| error.get("message").and_then(Value::as_str))
            })
            .collect();
        if details.is_empty() {
            failure.message
        } else {
            format!("{}: {}", failure.message, details.join(", "))
        }
    }

    fn error(&self) -> anyhow::Error {
        let message = self.message();
        let lowercase = message.to_lowercase();
        let has_no_requests_left = self
            .headers
            .get("x-ratelimit-remaining")
            .is_some_and(|remaining| remaining.as_bytes() == b"0");
        match self.status.as_u16() {
            401 => {
                anyhow!(
                    "GitHub no longer accepts this sign-in. Run `gh auth login` to sign in again"
                )
            }
            403 | 429
                if has_no_requests_left
                    || self.headers.contains_key("retry-after")
                    || lowercase.contains("rate limit") =>
            {
                anyhow!(RATE_LIMIT_MESSAGE)
            }
            403 if self.headers.contains_key("x-github-sso") || lowercase.contains("saml") => {
                anyhow!(SSO_MESSAGE)
            }
            403 => anyhow!("GitHub does not allow this: {message}"),
            404 => anyhow!("GitHub can't find this, or the account has no access to it"),
            500.. => anyhow!(
                "GitHub has a problem right now ({}). Try again",
                self.status
            ),
            _ if message.is_empty() => anyhow!("GitHub returned {}", self.status),
            _ => anyhow!("GitHub refused this: {message}"),
        }
    }

    fn ensure_success(self) -> Result<Self> {
        if self.status.is_success() {
            Ok(self)
        } else {
            Err(self.error())
        }
    }
}

impl GitHubClient {
    pub fn new(
        http_client: Arc<dyn HttpClient>,
        token: Arc<str>,
        repository: RepositoryName,
    ) -> Self {
        Self {
            http_client,
            token,
            repository,
        }
    }

    pub fn repository(&self) -> &RepositoryName {
        &self.repository
    }

    /// Branches of forks can have the same name as a branch of this repository,
    /// so their name alone is not enough. `gh` adds the owner when it has to.
    pub fn is_checked_out(
        &self,
        pull_request: &PullRequest,
        branch: Option<&str>,
        commit: Option<&str>,
    ) -> bool {
        let summary = &pull_request.summary;
        match &summary.head_owner {
            Some(owner) if self.is_owner(owner) => branch == Some(summary.head_ref.as_ref()),
            owner => {
                commit == Some(pull_request.head_sha.as_ref())
                    || owner.as_ref().is_some_and(|owner| {
                        branch
                            .is_some_and(|branch| branch == format!("{owner}/{}", summary.head_ref))
                    })
            }
        }
    }

    /// The branch of a pull request, with its owner if it is from a fork.
    pub fn head_label(&self, summary: &PullRequestSummary) -> SharedString {
        match &summary.head_owner {
            Some(owner) if !self.is_owner(owner) => format!("{owner}:{}", summary.head_ref).into(),
            _ => summary.head_ref.clone(),
        }
    }

    /// The owner can be written differently in the address of the remote.
    fn is_owner(&self, owner: &str) -> bool {
        owner.eq_ignore_ascii_case(&self.repository.owner)
    }

    async fn send(&self, method: Method, url: &str, body: Option<&Value>) -> Result<RestResponse> {
        let request = Request::builder()
            .method(method)
            .uri(url)
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Accept", "application/vnd.github+json")
            .header("Content-Type", "application/json")
            .header("User-Agent", "Kade")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .timeout(REQUEST_TIMEOUT)
            .body(match body {
                Some(body) => AsyncBody::from(serde_json::to_vec(body)?),
                None => AsyncBody::empty(),
            })
            // The error is left out because it is about the headers, which hold the token.
            .ok()
            .context("could not build the request to GitHub")?;
        let mut response = self
            .http_client
            .send(request)
            .await
            .context("could not reach GitHub")?;
        let mut body = Vec::new();
        response
            .body_mut()
            .read_to_end(&mut body)
            .await
            .context("the connection to GitHub was interrupted")?;
        Ok(RestResponse {
            status: response.status(),
            headers: response.headers().clone(),
            body,
        })
    }

    async fn rest(&self, method: Method, path: &str, body: Option<&Value>) -> Result<RestResponse> {
        let RepositoryName { owner, name } = &self.repository;
        self.send(
            method,
            &format!("{API_URL}/repos/{owner}/{name}/{path}"),
            body,
        )
        .await
    }

    async fn graphql(&self, query: &str, variables: Value) -> Result<Value> {
        let body = json!({ "query": query, "variables": variables });
        let response = self
            .send(Method::POST, &format!("{API_URL}/graphql"), Some(&body))
            .await?
            .ensure_success()?;
        let response: GraphqlResponse = serde_json::from_slice(&response.body)
            .context("GitHub sent an answer that Kade doesn't understand")?;
        if !response.errors.is_empty() {
            let is_usable =
                response.data.is_some() && response.errors.iter().all(GraphqlError::hides_a_detail);
            let mut messages: Vec<String> =
                response.errors.iter().map(GraphqlError::describe).collect();
            messages.dedup();
            let messages = messages.join(". ");
            ensure!(is_usable, "{messages}");
            log::warn!("GitHub left out a part of the pull request: {messages}");
        }
        response.data.context("GitHub sent an empty answer")
    }

    async fn collect<T: DeserializeOwned>(
        &self,
        query: &str,
        mut variables: Value,
        pointer: &str,
        mut after: Option<String>,
    ) -> Result<Vec<T>> {
        let mut collected = Vec::new();
        loop {
            if let Some(variables) = variables.as_object_mut() {
                variables.insert("after".to_string(), json!(after));
            }
            let mut data = self.graphql(query, variables.clone()).await?;
            let connection = data
                .pointer_mut(pointer)
                .map(Value::take)
                .unwrap_or_default();
            if connection.is_null() {
                break;
            }
            let page: Page<T> = parse(connection)?;
            collected.extend(page.nodes.unwrap_or_default().into_iter().flatten());
            if !page.page_info.has_next_page {
                break;
            }
            ensure!(
                page.page_info.end_cursor.is_some() && page.page_info.end_cursor != after,
                "GitHub did not say how to load the rest of the pull request"
            );
            after = page.page_info.end_cursor;
        }
        Ok(collected)
    }

    async fn collect_from_pull_request<T: DeserializeOwned>(
        &self,
        query: &str,
        number: u64,
        pointer: &str,
    ) -> Result<Vec<T>> {
        self.collect(query, self.pull_request_variables(number), pointer, None)
            .await
    }

    fn pull_request_variables(&self, number: u64) -> Value {
        json!({
            "owner": self.repository.owner.as_ref(),
            "name": self.repository.name.as_ref(),
            "number": number,
        })
    }

    pub async fn list_open(&self) -> Result<PullRequestList> {
        let RepositoryName { owner, name } = &self.repository;
        let search = |filter: &str| format!("repo:{owner}/{name} is:pr is:open {filter}:@me");
        let data = self
            .graphql(
                &format!("{LIST_QUERY}{SUMMARY_FRAGMENT}"),
                json!({
                    "owner": owner.as_ref(),
                    "name": name.as_ref(),
                    "awaiting": search("review-requested"),
                    "mine": search("author"),
                }),
            )
            .await?;
        let data: ListData = parse(data)?;

        let mut open: Vec<PullRequestSummary> = Vec::new();
        let total_count = data.repository.pull_requests.total_count;
        // Awaiting ones come first, so that the copies without the flag are dropped.
        let found = data
            .awaiting
            .into_items()
            .map(|node| node.into_summary(true))
            .chain(
                data.mine
                    .into_items()
                    .chain(data.repository.pull_requests.nodes.into_items())
                    .map(|node| node.into_summary(false)),
            );
        for summary in found {
            if !open.iter().any(|known| known.number == summary.number) {
                open.push(summary);
            }
        }
        open.sort_by_key(|summary| std::cmp::Reverse(summary.updated_at));
        Ok(PullRequestList {
            viewer: data.viewer.login.into(),
            has_more: total_count > open.len(),
            open,
        })
    }

    /// Everything about a pull request apart from the contents of its files.
    pub async fn load(&self, number: u64) -> Result<PullRequest> {
        const CONNECTION: &str = "/repository/pullRequest/connection";
        const CHECKS: &str = "/repository/pullRequest/statusCheckRollup/connection";

        let main_query = format!("{PULL_REQUEST_QUERY}{SUMMARY_FRAGMENT}");
        let (data, commits, checks, timeline, files, threads) = futures::try_join!(
            self.graphql(&main_query, self.pull_request_variables(number)),
            self.collect_from_pull_request::<CommitItem>(COMMITS_QUERY, number, CONNECTION),
            self.collect_from_pull_request::<CheckNode>(CHECKS_QUERY, number, CHECKS),
            self.collect_from_pull_request::<TimelineNode>(TIMELINE_QUERY, number, CONNECTION),
            self.load_files(number),
            self.load_threads(number),
        )?;
        let data: PullRequestData = parse(data)?;
        let repository = data.repository;
        let merge_methods = repository.merge_methods();
        let pull_request = repository.pull_request;
        let author = login(pull_request.summary.author.as_ref().map(|author| Actor {
            login: author.login.clone(),
        }));
        let viewer: SharedString = data.viewer.login.into();
        let reviewers = reviewers(
            &author,
            pull_request.review_requests,
            pull_request.latest_opinionated_reviews,
            pull_request.latest_reviews,
        );
        let awaits_my_review = reviewers.iter().any(|reviewer| {
            !reviewer.is_team && reviewer.state.is_none() && reviewer.name == viewer
        });

        Ok(PullRequest {
            id: pull_request.id.into(),
            merge_status: merge_status(
                pull_request.summary.is_draft,
                &pull_request.mergeable,
                &pull_request.merge_state_status,
            ),
            summary: pull_request.summary.into_summary(awaits_my_review),
            body: pull_request.body.into(),
            url: pull_request.url.into(),
            created_at: pull_request.created_at,
            base_ref: pull_request.base_ref_name.into(),
            base_sha: pull_request.base_ref_oid.into(),
            head_sha: pull_request.head_ref_oid.into(),
            additions: pull_request.additions,
            deletions: pull_request.deletions,
            viewer,
            viewer_can_update: pull_request.viewer_can_update,
            viewer_can_merge: matches!(
                repository.viewer_permission.as_deref(),
                Some("ADMIN" | "MAINTAIN" | "WRITE")
            ),
            pending_review: pull_request
                .pending_reviews
                .into_iter()
                .flat_map(Nodes::into_items)
                .find(|review| review.viewer_did_author)
                .map(|review| review.id.into()),
            assignees: pull_request
                .assignees
                .into_items()
                .map(|assignee| assignee.login.into())
                .collect(),
            reviewers,
            commits: commits.into_iter().map(|item| item.commit.into()).collect(),
            checks: checks.into_iter().map(Check::from).collect(),
            timeline: timeline
                .into_iter()
                .filter_map(TimelineNode::into_item)
                .collect(),
            threads,
            files,
            merge_methods,
            auto_merge_allowed: repository.auto_merge_allowed,
            auto_merge_enabled: pull_request.auto_merge_request.is_some(),
            has_merge_queue: pull_request.is_merge_queue_enabled,
            is_in_merge_queue: pull_request.is_in_merge_queue,
        })
    }

    async fn load_files(&self, number: u64) -> Result<Vec<ChangedFile>> {
        let nodes: Vec<FileNode> = self
            .collect_from_pull_request(FILES_QUERY, number, "/repository/pullRequest/connection")
            .await?;
        // Only the REST API knows the old names of renamed files.
        let has_renames = nodes
            .iter()
            .any(|file| matches!(file.change_type.as_str(), "RENAMED" | "COPIED"));
        let mut previous_paths = if has_renames {
            self.load_previous_paths(number).await?
        } else {
            HashMap::default()
        };
        Ok(nodes
            .into_iter()
            .map(|file| ChangedFile {
                previous_path: previous_paths.remove(&file.path),
                path: file.path.into(),
                change: match file.change_type.as_str() {
                    "ADDED" => FileChange::Added,
                    "DELETED" => FileChange::Deleted,
                    "RENAMED" | "COPIED" => FileChange::Renamed,
                    _ => FileChange::Modified,
                },
                additions: file.additions,
                deletions: file.deletions,
                // A file that changed after it was viewed counts as `DISMISSED`.
                is_viewed: file.viewer_viewed_state == "VIEWED",
            })
            .collect())
    }

    async fn load_previous_paths(&self, number: u64) -> Result<HashMap<String, SharedString>> {
        const PER_PAGE: usize = 100;
        let mut previous_paths = HashMap::default();
        for page in 1.. {
            let response = self
                .rest(
                    Method::GET,
                    &format!("pulls/{number}/files?per_page={PER_PAGE}&page={page}"),
                    None,
                )
                .await?
                .ensure_success()?;
            let files: Vec<RestFile> = serde_json::from_slice(&response.body)
                .context("GitHub sent an answer that Kade doesn't understand")?;
            let is_last = files.len() < PER_PAGE;
            previous_paths.extend(files.into_iter().filter_map(|file| {
                Some((file.filename, SharedString::from(file.previous_filename?)))
            }));
            if is_last {
                break;
            }
        }
        Ok(previous_paths)
    }

    async fn load_threads(&self, number: u64) -> Result<Vec<ReviewThread>> {
        let nodes: Vec<ThreadNode> = self
            .collect_from_pull_request(THREADS_QUERY, number, "/repository/pullRequest/connection")
            .await?;
        let mut threads = Vec::with_capacity(nodes.len());
        for node in nodes {
            let next_page = node
                .comments
                .page_info
                .end_cursor
                .clone()
                .filter(|_| node.comments.page_info.has_next_page);
            let mut thread = ReviewThread::from(node);
            if next_page.is_some() {
                let rest: Vec<ThreadCommentNode> = self
                    .collect(
                        THREAD_COMMENTS_QUERY,
                        json!({ "id": thread.id.as_ref() }),
                        "/node/connection",
                        next_page,
                    )
                    .await?;
                thread
                    .comments
                    .extend(rest.into_iter().map(ReviewComment::from));
            }
            threads.push(thread);
        }
        Ok(threads)
    }

    /// The commit that both branches have in common, which is what GitHub
    /// compares the head with.
    pub async fn merge_base(&self, base_sha: &str, head_sha: &str) -> Result<SharedString> {
        #[derive(Deserialize)]
        struct Comparison {
            merge_base_commit: MergeBase,
        }
        #[derive(Deserialize)]
        struct MergeBase {
            sha: String,
        }

        // Only the first page lists the changed files, which are not needed here.
        let response = self
            .rest(
                Method::GET,
                &format!("compare/{base_sha}...{head_sha}?per_page=1&page=2"),
                None,
            )
            .await?
            .ensure_success()?;
        let comparison: Comparison = serde_json::from_slice(&response.body)
            .context("GitHub sent an answer that Kade doesn't understand")?;
        Ok(comparison.merge_base_commit.sha.into())
    }

    /// In the order of `files`.
    pub async fn load_contents(
        &self,
        merge_base: &str,
        head_sha: &str,
        files: &[ChangedFile],
    ) -> Result<Vec<FileContents>> {
        let expressions: Vec<String> = files
            .iter()
            .flat_map(|file| {
                let base_path = file.previous_path.as_ref().unwrap_or(&file.path);
                let base =
                    (file.change != FileChange::Added).then(|| format!("{merge_base}:{base_path}"));
                let head = (file.change != FileChange::Deleted)
                    .then(|| format!("{head_sha}:{}", file.path));
                base.into_iter().chain(head)
            })
            .collect();
        let requests: Vec<_> = expressions
            .chunks(BLOBS_PER_REQUEST)
            .map(|expressions| self.load_blobs(expressions))
            .collect();
        let batches: Vec<Vec<Blob>> = stream::iter(requests)
            .buffered(CONCURRENT_REQUESTS)
            .try_collect()
            .await?;

        let mut blobs = batches.into_iter().flatten();
        files
            .iter()
            .map(|file| {
                let mut next = |exists: bool| {
                    exists
                        .then(|| blobs.next().context("GitHub left out a file"))
                        .transpose()
                };
                let base = next(file.change != FileChange::Added)?;
                let head = next(file.change != FileChange::Deleted)?;
                Ok(match (base, head) {
                    (Some(Blob::Binary), _) | (_, Some(Blob::Binary)) => FileContents::Binary,
                    (Some(Blob::TooLarge), _) | (_, Some(Blob::TooLarge)) => FileContents::TooLarge,
                    (base, head) => {
                        let text = |blob: Option<Blob>| match blob {
                            Some(Blob::Text(text)) => Some(text),
                            _ => None,
                        };
                        FileContents::Text {
                            base: text(base),
                            head: text(head),
                        }
                    }
                })
            })
            .collect()
    }

    async fn load_blobs(&self, expressions: &[String]) -> Result<Vec<Blob>> {
        let mut parameters = String::new();
        let mut selections = String::new();
        let mut variables = serde_json::Map::new();
        variables.insert("owner".into(), json!(self.repository.owner.as_ref()));
        variables.insert("name".into(), json!(self.repository.name.as_ref()));
        for (index, expression) in expressions.iter().enumerate() {
            parameters.push_str(&format!(", $expression{index}: String!"));
            selections.push_str(&format!(
                "blob{index}: object(expression: $expression{index}) {{ \
                 __typename ... on Blob {{ text isBinary isTruncated byteSize }} }}\n"
            ));
            variables.insert(format!("expression{index}"), json!(expression));
        }
        let query = format!(
            "query($owner: String!, $name: String!{parameters}) {{ \
             repository(owner: $owner, name: $name) {{ {selections} }} }}"
        );
        let mut data = self.graphql(&query, Value::Object(variables)).await?;
        (0..expressions.len())
            .map(|index| {
                let node = data
                    .pointer_mut(&format!("/repository/blob{index}"))
                    .map(Value::take)
                    .unwrap_or_default();
                Ok(Blob::from(parse::<Option<BlobNode>>(node)?))
            })
            .collect()
    }

    pub async fn add_comment(&self, pull_request_id: &str, body: &str) -> Result<()> {
        self.graphql(
            "mutation($id: ID!, $body: String!) {
               addComment(input: {subjectId: $id, body: $body}) { clientMutationId }
             }",
            json!({ "id": pull_request_id, "body": body }),
        )
        .await?;
        Ok(())
    }

    pub async fn edit_comment(&self, comment_id: &str, body: &str) -> Result<()> {
        self.graphql(
            "mutation($id: ID!, $body: String!) {
               updateIssueComment(input: {id: $id, body: $body}) { clientMutationId }
             }",
            json!({ "id": comment_id, "body": body }),
        )
        .await?;
        Ok(())
    }

    pub async fn edit_body(&self, pull_request_id: &str, body: &str) -> Result<()> {
        self.graphql(
            "mutation($id: ID!, $body: String!) {
               updatePullRequest(input: {pullRequestId: $id, body: $body}) { clientMutationId }
             }",
            json!({ "id": pull_request_id, "body": body }),
        )
        .await?;
        Ok(())
    }

    /// Adds to the viewer's pending review, which is started when there is none.
    pub async fn add_thread_to_review(
        &self,
        pull_request: &PullRequest,
        thread: NewReviewThread,
    ) -> Result<()> {
        let (review, is_new) = match &pull_request.pending_review {
            Some(review) => (review.to_string(), false),
            None => (self.start_review(pull_request).await?, true),
        };
        let start_line = thread.start_line.filter(|start| *start < thread.line);
        let added = self
            .graphql(
                "mutation(
                   $review: ID!, $path: String!, $body: String!, $line: Int!, $side: DiffSide!,
                   $startLine: Int, $startSide: DiffSide
                 ) {
                   addPullRequestReviewThread(input: {
                     pullRequestReviewId: $review, path: $path, body: $body, line: $line,
                     side: $side, startLine: $startLine, startSide: $startSide
                   }) { thread { id } }
                 }",
                json!({
                    "review": &review,
                    "path": thread.path.as_ref(),
                    "body": thread.body,
                    "line": thread.line,
                    "side": thread.side.api_name(),
                    "startLine": start_line,
                    "startSide": start_line.map(|_| thread.side.api_name()),
                }),
            )
            .await
            .and_then(|data| {
                // GitHub answers with no thread, and no error, when the line is
                // not a part of the diff.
                let has_thread = data
                    .pointer("/addPullRequestReviewThread/thread/id")
                    .is_some_and(Value::is_string);
                ensure!(has_thread, "GitHub does not accept comments on this line");
                Ok(())
            });
        if added.is_err() && is_new {
            self.discard_review(&review).await.log_err();
        }
        added
    }

    async fn start_review(&self, pull_request: &PullRequest) -> Result<String> {
        let data = self
            .graphql(
                "mutation($id: ID!, $commit: GitObjectID!) {
                   addPullRequestReview(input: {pullRequestId: $id, commitOID: $commit}) {
                     pullRequestReview { id }
                   }
                 }",
                json!({
                    "id": pull_request.id.as_ref(),
                    "commit": pull_request.head_sha.as_ref(),
                }),
            )
            .await?;
        data.pointer("/addPullRequestReview/pullRequestReview/id")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .context("GitHub did not start a review")
    }

    /// Posts straight away. GitHub rejects this while a review is pending.
    pub async fn add_single_thread(
        &self,
        pull_request: &PullRequest,
        thread: NewReviewThread,
    ) -> Result<()> {
        let mut body = json!({
            "body": thread.body,
            "commit_id": pull_request.head_sha.as_ref(),
            "path": thread.path.as_ref(),
            "line": thread.line,
            "side": thread.side.api_name(),
        });
        if let Some(start_line) = thread.start_line.filter(|start| *start < thread.line)
            && let Some(body) = body.as_object_mut()
        {
            body.insert("start_line".into(), json!(start_line));
            body.insert("start_side".into(), json!(thread.side.api_name()));
        }
        self.rest(
            Method::POST,
            &format!("pulls/{}/comments", pull_request.summary.number),
            Some(&body),
        )
        .await?
        .ensure_success()?;
        Ok(())
    }

    /// Joins `pending_review` when there is one, and is posted straight away otherwise.
    pub async fn reply_to_thread(
        &self,
        thread_id: &str,
        pending_review: Option<&str>,
        body: &str,
    ) -> Result<()> {
        if let Some(review) = pending_review {
            self.graphql(
                "mutation($review: ID!, $thread: ID!, $body: String!) {
                   addPullRequestReviewThreadReply(input: {
                     pullRequestReviewId: $review, pullRequestReviewThreadId: $thread, body: $body
                   }) { clientMutationId }
                 }",
                json!({ "review": review, "thread": thread_id, "body": body }),
            )
            .await?;
            return Ok(());
        }

        // Only the REST API promises that the reply doesn't end up in a pending review.
        let data = self
            .graphql(THREAD_TARGET_QUERY, json!({ "id": thread_id }))
            .await?;
        let number = data
            .pointer("/node/pullRequest/number")
            .and_then(Value::as_u64);
        let comment = data
            .pointer("/node/comments/nodes/0/fullDatabaseId")
            .and_then(|id| match id {
                Value::String(id) => id.parse().ok(),
                id => id.as_u64(),
            });
        let (Some(number), Some(comment)) = (number, comment) else {
            bail!("This thread no longer exists");
        };
        self.rest(
            Method::POST,
            &format!("pulls/{number}/comments/{comment}/replies"),
            Some(&json!({ "body": body })),
        )
        .await?
        .ensure_success()?;
        Ok(())
    }

    pub async fn edit_review_comment(&self, comment_id: &str, body: &str) -> Result<()> {
        self.graphql(
            "mutation($id: ID!, $body: String!) {
               updatePullRequestReviewComment(
                 input: {pullRequestReviewCommentId: $id, body: $body}
               ) { clientMutationId }
             }",
            json!({ "id": comment_id, "body": body }),
        )
        .await?;
        Ok(())
    }

    pub async fn delete_review_comment(&self, comment_id: &str) -> Result<()> {
        self.graphql(
            "mutation($id: ID!) {
               deletePullRequestReviewComment(input: {id: $id}) { clientMutationId }
             }",
            json!({ "id": comment_id }),
        )
        .await?;
        Ok(())
    }

    pub async fn set_thread_resolved(&self, thread_id: &str, resolved: bool) -> Result<()> {
        let mutation = if resolved {
            "mutation($id: ID!) {
               resolveReviewThread(input: {threadId: $id}) { clientMutationId }
             }"
        } else {
            "mutation($id: ID!) {
               unresolveReviewThread(input: {threadId: $id}) { clientMutationId }
             }"
        };
        self.graphql(mutation, json!({ "id": thread_id })).await?;
        Ok(())
    }

    /// Submits the pending review, or a new one without line comments.
    pub async fn submit_review(
        &self,
        pull_request: &PullRequest,
        verdict: ReviewVerdict,
        body: &str,
    ) -> Result<()> {
        let event = verdict.api_name();
        // GitHub rejects an empty body for some verdicts, but not a missing one.
        let body = (!body.trim().is_empty()).then_some(body);
        match &pull_request.pending_review {
            Some(review) => {
                self.graphql(
                    "mutation($review: ID!, $event: PullRequestReviewEvent!, $body: String) {
                       submitPullRequestReview(
                         input: {pullRequestReviewId: $review, event: $event, body: $body}
                       ) { clientMutationId }
                     }",
                    json!({ "review": review.as_ref(), "event": event, "body": body }),
                )
                .await?
            }
            None => {
                self.graphql(
                    "mutation(
                       $id: ID!, $commit: GitObjectID!, $event: PullRequestReviewEvent!,
                       $body: String
                     ) {
                       addPullRequestReview(input: {
                         pullRequestId: $id, commitOID: $commit, event: $event, body: $body
                       }) { clientMutationId }
                     }",
                    json!({
                        "id": pull_request.id.as_ref(),
                        "commit": pull_request.head_sha.as_ref(),
                        "event": event,
                        "body": body,
                    }),
                )
                .await?
            }
        };
        Ok(())
    }

    pub async fn discard_review(&self, review_id: &str) -> Result<()> {
        self.graphql(
            "mutation($id: ID!) {
               deletePullRequestReview(input: {pullRequestReviewId: $id}) { clientMutationId }
             }",
            json!({ "id": review_id }),
        )
        .await?;
        Ok(())
    }

    pub async fn set_file_viewed(
        &self,
        pull_request_id: &str,
        path: &str,
        viewed: bool,
    ) -> Result<()> {
        let mutation = if viewed {
            "mutation($id: ID!, $path: String!) {
               markFileAsViewed(input: {pullRequestId: $id, path: $path}) { clientMutationId }
             }"
        } else {
            "mutation($id: ID!, $path: String!) {
               unmarkFileAsViewed(input: {pullRequestId: $id, path: $path}) { clientMutationId }
             }"
        };
        self.graphql(mutation, json!({ "id": pull_request_id, "path": path }))
            .await?;
        Ok(())
    }

    /// Merges, or adds to the merge queue when the base branch has one. Fails
    /// when the head is no longer `pull_request.head_sha`.
    pub async fn merge(
        &self,
        pull_request: &PullRequest,
        method: MergeMethod,
    ) -> Result<MergeOutcome> {
        if pull_request.has_merge_queue {
            self.graphql(
                "mutation($id: ID!, $head: GitObjectID!) {
                   enqueuePullRequest(input: {pullRequestId: $id, expectedHeadOid: $head}) {
                     clientMutationId
                   }
                 }",
                json!({
                    "id": pull_request.id.as_ref(),
                    "head": pull_request.head_sha.as_ref(),
                }),
            )
            .await?;
            return Ok(MergeOutcome::Queued);
        }

        let response = self
            .rest(
                Method::PUT,
                &format!("pulls/{}/merge", pull_request.summary.number),
                Some(&json!({
                    "sha": pull_request.head_sha.as_ref(),
                    "merge_method": method.rest_name(),
                })),
            )
            .await?;
        match response.status.as_u16() {
            405 => bail!(
                "This pull request can't be merged yet: {}",
                response.message()
            ),
            409 => bail!(
                "The branch has changed since it was loaded, so it was not merged. \
                 Look at the new commits and try again"
            ),
            _ => response.ensure_success()?,
        };
        Ok(MergeOutcome::Merged)
    }

    pub async fn set_auto_merge(
        &self,
        pull_request: &PullRequest,
        method: Option<MergeMethod>,
    ) -> Result<()> {
        match method {
            Some(method) => {
                self.graphql(
                    "mutation($id: ID!, $head: GitObjectID!, $method: PullRequestMergeMethod!) {
                       enablePullRequestAutoMerge(input: {
                         pullRequestId: $id, expectedHeadOid: $head, mergeMethod: $method
                       }) { clientMutationId }
                     }",
                    json!({
                        "id": pull_request.id.as_ref(),
                        "head": pull_request.head_sha.as_ref(),
                        "method": method.graphql_name(),
                    }),
                )
                .await?
            }
            None => {
                self.graphql(
                    "mutation($id: ID!) {
                       disablePullRequestAutoMerge(input: {pullRequestId: $id}) { clientMutationId }
                     }",
                    json!({ "id": pull_request.id.as_ref() }),
                )
                .await?
            }
        };
        Ok(())
    }

    pub async fn leave_merge_queue(&self, pull_request_id: &str) -> Result<()> {
        self.graphql(
            "mutation($id: ID!) { dequeuePullRequest(input: {id: $id}) { clientMutationId } }",
            json!({ "id": pull_request_id }),
        )
        .await?;
        Ok(())
    }

    /// Merges the base branch into the head branch.
    pub async fn update_branch(&self, pull_request: &PullRequest) -> Result<()> {
        self.graphql(
            "mutation($id: ID!, $head: GitObjectID!) {
               updatePullRequestBranch(input: {
                 pullRequestId: $id, expectedHeadOid: $head, updateMethod: MERGE
               }) { clientMutationId }
             }",
            json!({
                "id": pull_request.id.as_ref(),
                "head": pull_request.head_sha.as_ref(),
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn set_draft(&self, pull_request_id: &str, draft: bool) -> Result<()> {
        let mutation = if draft {
            "mutation($id: ID!) {
               convertPullRequestToDraft(input: {pullRequestId: $id}) { clientMutationId }
             }"
        } else {
            "mutation($id: ID!) {
               markPullRequestReadyForReview(input: {pullRequestId: $id}) { clientMutationId }
             }"
        };
        self.graphql(mutation, json!({ "id": pull_request_id }))
            .await?;
        Ok(())
    }

    pub async fn set_open(&self, pull_request_id: &str, open: bool) -> Result<()> {
        let mutation = if open {
            "mutation($id: ID!) {
               reopenPullRequest(input: {pullRequestId: $id}) { clientMutationId }
             }"
        } else {
            "mutation($id: ID!) {
               closePullRequest(input: {pullRequestId: $id}) { clientMutationId }
             }"
        };
        self.graphql(mutation, json!({ "id": pull_request_id }))
            .await?;
        Ok(())
    }
}

fn parse<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).context("GitHub sent an answer that Kade doesn't understand")
}

/// Checks out the branch of a pull request, also from forks, with `gh`.
pub async fn checkout(directory: &Path, client: &GitHubClient, number: u64) -> Result<()> {
    let RepositoryName { owner, name } = &client.repository;
    let output = new_command(git_ui::github_account::gh_program()?)
        .current_dir(directory)
        .env("GH_TOKEN", client.token.as_ref())
        // Nobody can answer questions here.
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["pr", "checkout", &number.to_string(), "--repo"])
        .arg(format!("{owner}/{name}"))
        .output()
        .await
        .context("failed to run gh")?;
    let message = String::from_utf8_lossy(&output.stderr);
    ensure!(
        output.status.success(),
        "Could not check out the branch: {}",
        message.trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        TestAppContext,
        http_client::{FakeHttpClient, Response},
    };
    use pretty_assertions::assert_eq;
    use std::sync::Mutex;

    type Requests = Arc<Mutex<Vec<(String, Value)>>>;

    /// Answers each request with the status and JSON that `answer` gives for its
    /// URL and body.
    fn fake_client(
        answer: impl Fn(&str, &Value) -> (u16, Value) + Send + Sync + 'static,
    ) -> (GitHubClient, Requests) {
        let requests = Requests::default();
        let answer = Arc::new(answer);
        let http_client = FakeHttpClient::create({
            let requests = requests.clone();
            move |mut request| {
                let requests = requests.clone();
                let answer = answer.clone();
                async move {
                    let mut body = Vec::new();
                    request.body_mut().read_to_end(&mut body).await?;
                    let body = serde_json::from_slice(&body).unwrap_or_default();
                    let url = format!("{} {}", request.method(), request.uri());
                    let (status, response) = answer(&url, &body);
                    requests
                        .lock()
                        .expect("requests should not be poisoned")
                        .push((url, body));
                    Ok(Response::builder()
                        .status(status)
                        .body(serde_json::to_vec(&response)?.into())?)
                }
            }
        });
        let repository = RepositoryName {
            owner: "sam".into(),
            name: "bookshop".into(),
        };
        (
            GitHubClient::new(http_client, "secret-token".into(), repository),
            requests,
        )
    }

    fn is_query(body: &Value, part: &str) -> bool {
        body["query"]
            .as_str()
            .is_some_and(|query| query.contains(part))
    }

    fn summary_json(number: u64, author: Value) -> Value {
        json!({
            "number": number, "title": "Add free shipping", "state": "OPEN", "isDraft": false,
            "headRefName": "free-shipping", "updatedAt": format!("2026-12-{number:02}T10:00:00Z"),
            "totalCommentsCount": 3, "author": author, "headRepositoryOwner": { "login": "sam" },
            "labels": { "nodes": [{ "name": "checkout" }] },
            "statusCheckRollup": { "state": "SUCCESS" },
        })
    }

    fn page(nodes: Value, next: Option<&str>) -> Value {
        json!({ "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next }, "nodes": nodes })
    }

    fn connection(page: Value) -> Value {
        json!({ "data": { "repository": { "pullRequest": { "connection": page } } } })
    }

    fn pull_request_json() -> Value {
        let mut pull_request = summary_json(7, Value::Null);
        let details = json!({
            "id": "PR_7", "body": "Body", "url": "https://github.com/sam/bookshop/pull/7",
            "createdAt": "2026-12-01T10:00:00Z", "baseRefName": "main", "baseRefOid": "base",
            "headRefOid": "head", "additions": 4, "deletions": 1, "viewerCanUpdate": true,
            "mergeable": "MERGEABLE", "mergeStateStatus": "BLOCKED",
            "isMergeQueueEnabled": false, "isInMergeQueue": false, "autoMergeRequest": null,
            "pendingReviews": { "nodes": [{ "id": "PRR_1", "viewerDidAuthor": true }] },
            "assignees": { "nodes": [{ "login": "sam" }] },
            "reviewRequests": { "nodes": [
                { "requestedReviewer": { "__typename": "Team", "name": "Shop" } },
                { "requestedReviewer": { "__typename": "User", "login": "maria" } },
                { "requestedReviewer": null },
            ] },
            "latestOpinionatedReviews": { "nodes": [
                { "state": "APPROVED", "author": { "login": "alex" } },
            ] },
            "latestReviews": { "nodes": [
                { "state": "COMMENTED", "author": { "login": "alex" } },
                { "state": "CHANGES_REQUESTED", "author": { "login": "maria" } },
            ] },
        });
        if let (Some(pull_request), Some(details)) =
            (pull_request.as_object_mut(), details.as_object())
        {
            pull_request.extend(details.clone());
        }
        json!({ "data": {
            "viewer": { "login": "maria" },
            "repository": {
                "viewerPermission": "WRITE", "viewerDefaultMergeMethod": "SQUASH",
                "autoMergeAllowed": true, "mergeCommitAllowed": true, "squashMergeAllowed": true,
                "rebaseMergeAllowed": false, "pullRequest": pull_request,
            },
        } })
    }

    fn answer_load(url: &str, body: &Value) -> (u16, Value) {
        let after = body["variables"]["after"].as_str();
        let commit = |sha: &str| {
            json!({ "commit": {
                "oid": sha, "messageHeadline": "Subject", "committedDate": "2026-12-02T10:00:00Z",
                "author": { "name": "Sam", "user": null },
            } })
        };
        let comment = |id: &str, state: &str| {
            json!({
                "id": id, "body": "Text", "createdAt": "2026-12-03T10:00:00Z", "state": state,
                "viewerCanUpdate": false, "author": null,
            })
        };
        let response = if url.contains("/files?") {
            json!([{ "filename": "new.js", "previous_filename": "old.js" }])
        } else if is_query(body, "node(id: $id)") {
            assert_eq!(after, Some("comments-1"));
            json!({ "data": { "node": {
                "connection": page(json!([comment("C2", "PENDING")]), None),
            } } })
        } else if is_query(body, "connection: commits") {
            match after {
                None => connection(page(json!([commit("one")]), Some("commits-1"))),
                Some(_) => connection(page(json!([commit("two")]), None)),
            }
        } else if is_query(body, "connection: contexts") {
            json!({ "data": { "repository": { "pullRequest": { "statusCheckRollup": {
                "connection": page(json!([
                    { "__typename": "CheckRun", "name": "test", "status": "COMPLETED",
                      "conclusion": "SUCCESS", "title": "", "detailsUrl": "https://ci.test" },
                    { "__typename": "CheckRun", "name": "lint", "status": "QUEUED",
                      "conclusion": null, "title": null, "detailsUrl": null },
                    { "__typename": "StatusContext", "context": "deploy", "state": "ERROR",
                      "description": "Broken", "targetUrl": null },
                ]), None),
            } } } } })
        } else if is_query(body, "connection: timelineItems") {
            connection(page(
                json!([
                    { "__typename": "IssueComment", "id": "IC_1", "body": "Hello",
                      "createdAt": "2026-12-02T10:00:00Z", "viewerCanUpdate": true,
                      "author": { "login": "maria" } },
                    { "__typename": "PullRequestReview", "reviewState": "PENDING", "body": "",
                      "createdAt": "2026-12-02T10:00:00Z", "submittedAt": null, "author": null },
                    { "__typename": "PullRequestReview", "reviewState": "APPROVED", "body": "",
                      "createdAt": "2026-12-02T10:00:00Z", "submittedAt": "2026-12-03T10:00:00Z",
                      "author": null },
                ]),
                None,
            ))
        } else if is_query(body, "connection: files") {
            connection(page(
                json!([
                    { "path": "new.js", "changeType": "RENAMED", "additions": 1, "deletions": 0,
                      "viewerViewedState": "VIEWED" },
                    { "path": "cart.js", "changeType": "CHANGED", "additions": 1, "deletions": 0,
                      "viewerViewedState": "DISMISSED" },
                ]),
                None,
            ))
        } else if is_query(body, "connection: reviewThreads") {
            connection(page(
                json!([{
                    "id": "T1", "path": "cart.js", "diffSide": "RIGHT", "startDiffSide": "RIGHT",
                    "line": 9, "startLine": 7, "isResolved": true, "isOutdated": false,
                    "viewerCanResolve": false, "viewerCanUnresolve": true, "viewerCanReply": true,
                    "comments": page(json!([comment("C1", "SUBMITTED")]), Some("comments-1")),
                }]),
                None,
            ))
        } else {
            pull_request_json()
        };
        (200, response)
    }

    #[test]
    fn test_parse_repository() {
        let parse = |url| {
            parse_repository(url)
                .map(|repository| format!("{}/{}", repository.owner, repository.name))
        };
        for url in [
            "https://github.com/sam/book.shop",
            "https://sam@github.com/sam/book.shop.git",
            "https://github.com/sam/book.shop/",
            "git@github.com:sam/book.shop.git",
            "ssh://git@github.com/sam/book.shop.git",
        ] {
            assert_eq!(parse(url).as_deref(), Some("sam/book.shop"), "{url}");
        }
        for url in [
            "https://gitlab.com/sam/bookshop",
            "https://github.com/sam",
            "https://github.com/sam/bookshop/pulls",
            "git@github.com:sam/..",
            "/Users/sam/bookshop",
            "",
        ] {
            assert_eq!(parse(url), None, "{url}");
        }
    }

    #[gpui::test]
    async fn test_list_marks_requested_reviews(_: &mut TestAppContext) {
        let (client, requests) = fake_client(|_, _| {
            let author = json!({ "login": "alex" });
            (
                200,
                json!({ "data": {
                    "viewer": { "login": "maria" },
                    "repository": { "pullRequests": {
                        "totalCount": 9,
                        "nodes": [summary_json(5, author.clone()), summary_json(4, Value::Null)],
                    } },
                    "awaiting": { "nodes": [summary_json(4, Value::Null)] },
                    "mine": { "nodes": [summary_json(2, author)] },
                } }),
            )
        });
        let list = client.list_open().await.expect("the list should load");
        let found: Vec<_> = list
            .open
            .iter()
            .map(|summary| {
                (
                    summary.number,
                    summary.awaits_my_review,
                    summary.author.as_ref(),
                )
            })
            .collect();
        assert_eq!(
            found,
            [(5, false, "alex"), (4, true, "ghost"), (2, false, "alex")]
        );
        assert!(list.has_more);
        let requests = requests.lock().expect("requests should not be poisoned");
        assert_eq!(
            requests[0].1["variables"]["awaiting"],
            "repo:sam/bookshop is:pr is:open review-requested:@me"
        );
    }

    #[gpui::test]
    async fn test_load_follows_every_page(_: &mut TestAppContext) {
        let (client, _) = fake_client(answer_load);
        let pull_request = client.load(7).await.expect("the pull request should load");

        assert_eq!(pull_request.summary.author, "ghost");
        assert_eq!(pull_request.merge_status, MergeStatus::Blocked);
        assert_eq!(
            pull_request.merge_methods,
            [MergeMethod::Squash, MergeMethod::Merge]
        );
        assert_eq!(pull_request.pending_review.as_deref(), Some("PRR_1"));
        let shas: Vec<_> = pull_request
            .commits
            .iter()
            .map(|commit| commit.sha.as_ref())
            .collect();
        assert_eq!(shas, ["one", "two"]);
        let checks: Vec<_> = pull_request
            .checks
            .iter()
            .map(|check| check.state)
            .collect();
        assert_eq!(
            checks,
            [CheckState::Passed, CheckState::Pending, CheckState::Failed]
        );
        let reviewers: Vec<_> = pull_request
            .reviewers
            .iter()
            .map(|reviewer| (reviewer.name.as_ref(), reviewer.is_team, reviewer.state))
            .collect();
        assert_eq!(
            reviewers,
            [
                ("Shop", true, None),
                ("maria", false, None),
                ("alex", false, Some(ReviewState::Approved)),
            ]
        );
        assert!(pull_request.summary.awaits_my_review);
        assert_eq!(pull_request.timeline.len(), 2);
        assert_eq!(
            pull_request.files[0].previous_path.as_deref(),
            Some("old.js")
        );
        assert!(pull_request.files[0].is_viewed);
        assert!(!pull_request.files[1].is_viewed);

        let thread = &pull_request.threads[0];
        assert_eq!((thread.start_line, thread.line), (Some(7), Some(9)));
        assert!(thread.can_resolve);
        let pending: Vec<_> = thread
            .comments
            .iter()
            .map(|comment| comment.is_pending)
            .collect();
        assert_eq!(pending, [false, true]);
    }

    #[gpui::test]
    async fn test_branches_of_forks_are_not_mixed_up(_: &mut TestAppContext) {
        let (client, _) = fake_client(answer_load);
        let mut pull_request = client.load(7).await.expect("the pull request should load");
        let head_sha = pull_request.head_sha.clone();
        let branch = Some("free-shipping");

        pull_request.summary.head_owner = Some(client.repository().owner.clone());
        assert!(client.is_checked_out(&pull_request, branch, Some("other")));
        assert!(!client.is_checked_out(&pull_request, Some("main"), Some("other")));

        let uppercase_owner = client.repository().owner.to_uppercase();
        pull_request.summary.head_owner = Some(uppercase_owner.into());
        assert!(client.is_checked_out(&pull_request, branch, Some("other")));
        assert_eq!(client.head_label(&pull_request.summary), "free-shipping");

        pull_request.summary.head_owner = Some("someone-else".into());
        assert_eq!(
            client.head_label(&pull_request.summary),
            "someone-else:free-shipping"
        );
        assert!(!client.is_checked_out(&pull_request, branch, Some("other")));
        assert!(client.is_checked_out(&pull_request, branch, Some(&head_sha)));
        assert!(client.is_checked_out(&pull_request, Some("someone-else/free-shipping"), None));
    }

    #[gpui::test]
    async fn test_load_contents(_: &mut TestAppContext) {
        let (client, _) = fake_client(|_, body| {
            let mut repository = serde_json::Map::new();
            for index in 0.. {
                let Some(expression) = body["variables"][format!("expression{index}")].as_str()
                else {
                    break;
                };
                let blob = json!({
                    "__typename": "Blob", "text": expression,
                    "isBinary": expression.ends_with("logo.png"),
                    "isTruncated": expression.ends_with("huge.txt"), "byteSize": 10,
                });
                repository.insert(format!("blob{index}"), blob);
            }
            (200, json!({ "data": { "repository": repository } }))
        });
        let file = |path: &str, previous_path: Option<&str>, change| ChangedFile {
            path: path.to_string().into(),
            previous_path: previous_path.map(|path| path.to_string().into()),
            change,
            additions: 0,
            deletions: 0,
            is_viewed: false,
        };
        let mut files = vec![
            file("added.js", None, FileChange::Added),
            file("new.js", Some("old.js"), FileChange::Renamed),
            file("logo.png", None, FileChange::Modified),
            file("huge.txt", None, FileChange::Modified),
        ];
        files.extend((0..30).map(|_| file("cart.js", None, FileChange::Modified)));
        files.push(file("gone.js", None, FileChange::Deleted));

        let contents = client
            .load_contents("base", "head", &files)
            .await
            .expect("the contents should load");
        let text = |base: Option<&str>, head: Option<&str>| FileContents::Text {
            base: base.map(ToString::to_string),
            head: head.map(ToString::to_string),
        };
        assert_eq!(contents.len(), files.len());
        assert_eq!(contents[0], text(None, Some("head:added.js")));
        assert_eq!(contents[1], text(Some("base:old.js"), Some("head:new.js")));
        assert_eq!(contents[2], FileContents::Binary);
        assert_eq!(contents[3], FileContents::TooLarge);
        assert_eq!(
            contents[33],
            text(Some("base:cart.js"), Some("head:cart.js"))
        );
        assert_eq!(contents[34], text(Some("base:gone.js"), None));
    }

    #[gpui::test]
    async fn test_failed_comment_leaves_no_empty_review(_: &mut TestAppContext) {
        let (client, requests) = fake_client(|url, body| {
            if is_query(body, "addPullRequestReview(") {
                let review = json!({ "pullRequestReview": { "id": "PRR_new" } });
                (200, json!({ "data": { "addPullRequestReview": review } }))
            } else if is_query(body, "addPullRequestReviewThread(") {
                (
                    200,
                    json!({ "data": { "addPullRequestReviewThread": { "thread": null } } }),
                )
            } else if is_query(body, "deletePullRequestReview(") {
                (200, json!({ "data": {} }))
            } else {
                answer_load(url, body)
            }
        });
        let mut pull_request = client.load(7).await.expect("the pull request should load");
        let thread = NewReviewThread {
            path: "cart.js".into(),
            side: DiffSide::Left,
            line: 3,
            start_line: Some(3),
            body: "Why?".into(),
        };
        let count_deleted = |requests: &Requests| {
            requests
                .lock()
                .expect("requests should not be poisoned")
                .iter()
                .filter(|(_, body)| is_query(body, "deletePullRequestReview("))
                .count()
        };

        let result = client
            .add_thread_to_review(&pull_request, thread.clone())
            .await;
        assert!(result.is_err());
        assert_eq!(count_deleted(&requests), 0, "an older review must be kept");

        pull_request.pending_review = None;
        let result = client.add_thread_to_review(&pull_request, thread).await;
        assert!(result.is_err());
        assert_eq!(count_deleted(&requests), 1);
    }

    #[gpui::test]
    async fn test_merge_names_the_reviewed_commit(_: &mut TestAppContext) {
        let (client, requests) = fake_client(|url, body| {
            if url.starts_with("PUT") {
                (409, json!({ "message": "Head branch was modified" }))
            } else {
                answer_load(url, body)
            }
        });
        let pull_request = client.load(7).await.expect("the pull request should load");
        let error = client
            .merge(&pull_request, MergeMethod::Squash)
            .await
            .expect_err("a moved branch must not be merged");
        assert!(error.to_string().contains("has changed"), "{error}");
        let requests = requests.lock().expect("requests should not be poisoned");
        let (url, body) = requests.last().expect("a request should be sent");
        assert_eq!(
            url,
            "PUT https://api.github.com/repos/sam/bookshop/pulls/7/merge"
        );
        assert_eq!(body, &json!({ "sha": "head", "merge_method": "squash" }));
    }

    #[gpui::test]
    async fn test_errors_are_told_apart(_: &mut TestAppContext) {
        for (status, response, expected) in [
            (
                401,
                json!({ "message": "Bad credentials" }),
                "gh auth login",
            ),
            (
                403,
                json!({ "message": "API rate limit exceeded" }),
                "request limit",
            ),
            (
                403,
                json!({ "message": "Resource protected by organization SAML enforcement" }),
                "single sign-on",
            ),
            (
                403,
                json!({ "message": "No access" }),
                "does not allow this",
            ),
            (
                200,
                json!({ "data": null, "errors": [
                    { "type": "RATE_LIMITED", "message": "API rate limit exceeded" },
                ] }),
                "request limit",
            ),
            (
                200,
                json!({ "data": { "repository": null }, "errors": [{
                    "type": "FORBIDDEN", "path": ["repository"], "message": "Protected",
                    "extensions": { "saml_failure": true },
                }] }),
                "single sign-on",
            ),
        ] {
            let (client, _) = fake_client(move |_, _| (status, response.clone()));
            let error = client
                .list_open()
                .await
                .expect_err("the request should fail");
            let message = format!("{error:#}");
            assert!(message.contains(expected), "{message}");
            assert!(!message.contains("secret-token"));
        }
    }
}
