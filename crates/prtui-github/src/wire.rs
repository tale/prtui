//! GitHub's JSON shapes and their conversion to application domain types.
//!
//! Raw JSON stops here. The rest of the crate exchanges typed requests and
//! domain models, so a schema change cannot leak into application state.

use anyhow::{Context, Result};
use prtui_core::{
    AddedThread, ChangedFile, Comment, Commit, CommitLog, DiffLine, Event,
    EventKind, Meta, NewThread, Parent, PullRequest, PushedCommit, Review,
    ReviewEvent, ReviewThread, Side, Verdict, parse_patch,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Debug, Deserialize)]
struct File {
    filename: String,
    previous_filename: Option<String>,
    status: String,
    additions: u32,
    deletions: u32,
    patch: Option<String>,
}

impl From<File> for ChangedFile {
    fn from(file: File) -> Self {
        let lines = file.patch.as_deref().map(parse_patch).unwrap_or_default();

        Self {
            path: file.filename.into(),
            previous_path: file.previous_filename.map(Into::into),
            status: file.status,
            additions: file.additions,
            deletions: file.deletions,
            lines,
        }
    }
}

/// The path a `---`/`+++` header names, ignoring the side that is `/dev/null`.
fn header_path(line: &str) -> Option<&str> {
    line.strip_prefix("+++ b/")
        .or_else(|| line.strip_prefix("--- a/"))
}

fn take_patch(
    patches: &mut HashMap<String, Vec<DiffLine>>,
    path: Option<&str>,
    body: &mut String,
) {
    if let Some(path) = path
        && !body.is_empty()
    {
        patches.insert(path.to_string(), parse_patch(body));
    }

    body.clear();
}

/// Splits a whole-pull-request unified diff into a patch per wanted path.
///
/// A `diff --git` line can only be the next file's header, since every line of
/// a hunk carries a ` `, `+`, `-` or `\` prefix, and a `---` or `+++` line can
/// only name a path before the file's first hunk. A file nobody asked for is
/// skipped rather than parsed: the whole diff is fetched to recover the two or
/// three patches inside it that arrived empty.
pub fn split_diff(
    diff: &str,
    wanted: &HashSet<&str>,
) -> HashMap<String, Vec<DiffLine>> {
    let mut patches = HashMap::new();
    let mut path = None;
    let mut is_in_hunk = false;
    let mut body = String::new();

    for raw in diff.lines() {
        if raw.starts_with("diff --git ") {
            take_patch(&mut patches, path.take(), &mut body);
            is_in_hunk = false;
            continue;
        }

        if !is_in_hunk && !raw.starts_with("@@") {
            path = header_path(raw)
                .filter(|named| wanted.contains(named))
                .or(path);
            continue;
        }

        is_in_hunk = true;

        if path.is_some() {
            body.push_str(raw);
            body.push('\n');
        }
    }

    take_patch(&mut patches, path, &mut body);

    patches
}

fn convert_files(files: Vec<File>) -> Vec<ChangedFile> {
    files.into_iter().map(Into::into).collect()
}

/// One REST page, used by the paginated client.
pub fn file_page(bytes: &[u8]) -> Result<Vec<ChangedFile>> {
    let files = serde_json::from_slice(bytes)
        .context("unexpected /files page shape")?;
    Ok(convert_files(files))
}

/// A slurped list of REST pages, used by fixtures and other byte sources.
pub fn files(bytes: &[u8]) -> Result<Vec<ChangedFile>> {
    let pages: Vec<Vec<File>> = serde_json::from_slice(bytes)
        .context("expected array of pages from /files")?;
    let capacity = pages.iter().map(Vec::len).sum();
    let mut files = Vec::with_capacity(capacity);
    files.extend(pages.into_iter().flatten().map(Into::into));
    Ok(files)
}

/// The GraphQL response, shaped exactly as GitHub sends it.
///
/// Required fields deliberately have no defaults: a schema change is a parse
/// failure, not a plausible-looking empty value in the review.
#[derive(Deserialize)]
struct Response {
    data: ResponseData,
}

#[derive(Deserialize)]
struct ResponseData {
    repository: Option<Repository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    pull_request: Option<WirePullRequest>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
struct Author {
    login: String,
}

impl Author {
    /// An account that has since been deleted comes back as a null author.
    fn login(author: Option<Self>) -> String {
        author.map(|author| author.login).unwrap_or_default()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePullRequest {
    id: String,
    number: u32,
    title: String,
    state: String,
    is_draft: bool,
    author: Option<Author>,
    base_ref_name: String,
    head_ref_name: String,
    head_ref_oid: String,
    body: String,
    #[serde(default)]
    created_at: String,
    files: Nodes<WireChangedFile>,
    pending_review: Nodes<WireReview>,
    review_threads: Nodes<WireThread>,
    discussion: Nodes<WireDiscussionComment>,
    reviews: Nodes<WirePastReview>,
    timeline: Nodes<WireEvent>,
}

/// One timeline item, of the kinds the query asks for.
#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum WireEvent {
    PullRequestCommit {
        id: String,
        commit: WirePushedCommit,
    },
    HeadRefForcePushedEvent {
        #[serde(flatten)]
        common: WireEventCommon,
        #[serde(rename = "beforeCommit")]
        before: Option<WireShortOid>,
        #[serde(rename = "afterCommit")]
        after: Option<WireShortOid>,
    },
    LabeledEvent {
        #[serde(flatten)]
        common: WireEventCommon,
        label: WireLabel,
    },
    UnlabeledEvent {
        #[serde(flatten)]
        common: WireEventCommon,
        label: WireLabel,
    },
    ReviewRequestedEvent {
        #[serde(flatten)]
        common: WireEventCommon,
        #[serde(rename = "requestedReviewer")]
        reviewer: Option<WireEventReviewer>,
    },
    ReviewRequestRemovedEvent {
        #[serde(flatten)]
        common: WireEventCommon,
        #[serde(rename = "requestedReviewer")]
        reviewer: Option<WireEventReviewer>,
    },
    RenamedTitleEvent {
        #[serde(flatten)]
        common: WireEventCommon,
        #[serde(rename = "previousTitle")]
        previous: String,
        #[serde(rename = "currentTitle")]
        current: String,
    },
    BaseRefChangedEvent {
        #[serde(flatten)]
        common: WireEventCommon,
        #[serde(rename = "previousRefName")]
        previous: String,
        #[serde(rename = "currentRefName")]
        current: String,
    },
    ReadyForReviewEvent {
        #[serde(flatten)]
        common: WireEventCommon,
    },
    ConvertToDraftEvent {
        #[serde(flatten)]
        common: WireEventCommon,
    },
    MergedEvent {
        #[serde(flatten)]
        common: WireEventCommon,
        #[serde(rename = "mergeRefName")]
        into: String,
        commit: Option<WireShortOid>,
    },
    ClosedEvent {
        #[serde(flatten)]
        common: WireEventCommon,
    },
    ReopenedEvent {
        #[serde(flatten)]
        common: WireEventCommon,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireEventCommon {
    id: String,
    created_at: String,
    actor: Option<Author>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePushedCommit {
    abbreviated_oid: String,
    message_headline: String,
    committed_date: String,
    author: Option<WireGitActor>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireShortOid {
    abbreviated_oid: String,
}

#[derive(Deserialize)]
struct WireLabel {
    name: String,
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum WireEventReviewer {
    User {
        login: String,
    },
    Bot {
        login: String,
    },
    Mannequin {
        login: String,
    },
    Team {
        #[serde(rename = "combinedSlug")]
        combined_slug: String,
    },
}

impl WireEventReviewer {
    fn name(self) -> String {
        match self {
            Self::User { login }
            | Self::Bot { login }
            | Self::Mannequin { login } => format!("@{login}"),
            Self::Team { combined_slug } => format!("@{combined_slug}"),
        }
    }
}

impl From<WireEvent> for Event {
    fn from(event: WireEvent) -> Self {
        let (common, text) = match event {
            WireEvent::PullRequestCommit { id, commit } => {
                return Self {
                    id: id.into(),
                    actor: WireGitActor::display(commit.author),
                    created_at: commit.committed_date,
                    kind: EventKind::Commits {
                        count: 1,
                        commits: vec![PushedCommit {
                            oid: commit.abbreviated_oid,
                            title: commit.message_headline,
                        }],
                    },
                };
            }
            WireEvent::HeadRefForcePushedEvent {
                common,
                before,
                after,
            } => {
                let text = match (before, after) {
                    (Some(before), Some(after)) => format!(
                        "force-pushed from {} to {}",
                        before.abbreviated_oid, after.abbreviated_oid
                    ),
                    _ => "force-pushed the branch".to_owned(),
                };
                (common, text)
            }
            WireEvent::LabeledEvent { common, label } => {
                (common, format!("added the {} label", label.name))
            }
            WireEvent::UnlabeledEvent { common, label } => {
                (common, format!("removed the {} label", label.name))
            }
            // A team the viewer cannot see comes back as no one.
            WireEvent::ReviewRequestedEvent { common, reviewer } => {
                let text = match reviewer {
                    Some(reviewer) => {
                        format!("requested a review from {}", reviewer.name())
                    }
                    None => "requested a review".to_owned(),
                };
                (common, text)
            }
            WireEvent::ReviewRequestRemovedEvent { common, reviewer } => {
                let text = match reviewer {
                    Some(reviewer) => format!(
                        "removed the review request for {}",
                        reviewer.name()
                    ),
                    None => "removed a review request".to_owned(),
                };
                (common, text)
            }
            WireEvent::RenamedTitleEvent {
                common,
                previous,
                current,
            } => (
                common,
                format!("changed the title from {previous} to {current}"),
            ),
            WireEvent::BaseRefChangedEvent {
                common,
                previous,
                current,
            } => (
                common,
                format!("changed the base branch from {previous} to {current}"),
            ),
            WireEvent::ReadyForReviewEvent { common } => {
                (common, "marked this ready for review".to_owned())
            }
            WireEvent::ConvertToDraftEvent { common } => {
                (common, "marked this as a draft".to_owned())
            }
            WireEvent::MergedEvent {
                common,
                into,
                commit,
            } => {
                let text = match commit {
                    Some(commit) => format!(
                        "merged commit {} into {into}",
                        commit.abbreviated_oid
                    ),
                    None => format!("merged this into {into}"),
                };
                (common, text)
            }
            WireEvent::ClosedEvent { common } => {
                (common, "closed this".to_owned())
            }
            WireEvent::ReopenedEvent { common } => {
                (common, "reopened this".to_owned())
            }
        };

        Self {
            id: common.id.into(),
            actor: Author::login(common.actor),
            created_at: common.created_at,
            kind: EventKind::Other(text),
        }
    }
}

#[derive(Deserialize)]
struct WireReview {
    id: String,
}

/// `DISMISSED` is a file marked read whose diff changed since.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireChangedFile {
    path: String,
    viewer_viewed_state: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(
    clippy::struct_excessive_bools,
    reason = "mirrors the GraphQL thread fields one to one"
)]
struct WireThread {
    id: String,
    path: String,
    subject_type: String,
    line: Option<u32>,
    original_line: Option<u32>,
    start_line: Option<u32>,
    diff_side: String,
    start_diff_side: Option<String>,
    is_resolved: bool,
    is_outdated: bool,
    viewer_can_resolve: bool,
    viewer_can_unresolve: bool,
    comments: Nodes<WireComment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireComment {
    id: String,
    full_database_id: Option<RestId>,
    state: String,
    author: Option<Author>,
    body: String,
    created_at: String,
    pull_request_review: Option<WireReview>,
}

/// `fullDatabaseId` is a `BigInt`, serialized as a string by GitHub. Older
/// deployments return a JSON number for the same field.
#[derive(Deserialize)]
#[serde(untagged)]
enum RestId {
    Text(String),
    Number(u64),
}

impl RestId {
    fn value(self) -> Arc<str> {
        match self {
            Self::Text(text) => text.into(),
            Self::Number(id) => id.to_string().into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireDiscussionComment {
    id: String,
    full_database_id: Option<RestId>,
    author: Option<Author>,
    body: String,
    created_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WirePastReview {
    id: String,
    full_database_id: Option<RestId>,
    state: String,
    author: Option<Author>,
    body: String,
    submitted_at: Option<String>,
    comments: WireTotal,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireTotal {
    total_count: u32,
}

/// Every reply to a thread files a bodiless `COMMENTED` review of its own, so
/// those are dropped; the comments they carry already live in their threads.
/// A bodiless review that started one of `threads` is kept, since the thread
/// is what it says.
pub fn reviews(
    nodes: Vec<WirePastReview>,
    threads: &[ReviewThread],
) -> Vec<Review> {
    let is_started = |id: &str| {
        threads.iter().any(|thread| {
            thread
                .comments
                .first()
                .and_then(|comment| comment.review.as_deref())
                == Some(id)
        })
    };

    nodes
        .into_iter()
        .filter_map(|review| {
            let verdict = match review.state.as_str() {
                "APPROVED" => Verdict::Approved,
                "CHANGES_REQUESTED" => Verdict::ChangesRequested,
                "COMMENTED"
                    if !review.body.trim().is_empty()
                        || is_started(&review.id) =>
                {
                    Verdict::Commented
                }
                _ => return None,
            };

            Some(Review {
                id: review.id.into(),
                author: Author::login(review.author),
                verdict,
                body: review.body,
                submitted_at: review.submitted_at.unwrap_or_default(),
                comments: review.comments.total_count,
                link_target: review.full_database_id.map(RestId::value),
            })
        })
        .collect()
}

impl From<WireDiscussionComment> for Comment {
    fn from(comment: WireDiscussionComment) -> Self {
        Self {
            id: comment.id.into(),
            reply_target: comment.full_database_id.map(RestId::value),
            author: Author::login(comment.author),
            body: comment.body,
            created_at: comment.created_at,
            is_pending: false,
            review: None,
        }
    }
}

impl From<WireComment> for Comment {
    fn from(comment: WireComment) -> Self {
        Self {
            id: comment.id.into(),
            reply_target: comment.full_database_id.map(RestId::value),
            author: Author::login(comment.author),
            body: comment.body,
            created_at: comment.created_at,
            is_pending: comment.state == "PENDING",
            review: comment.pull_request_review.map(|review| review.id.into()),
        }
    }
}

impl From<WireThread> for ReviewThread {
    fn from(thread: WireThread) -> Self {
        let parse_side = |side: &str| match side {
            "LEFT" => Some(Side::Left),
            "RIGHT" => Some(Side::Right),
            _ => None,
        };

        Self {
            id: thread.id.into(),
            path: thread.path.into(),
            line: thread.line,
            original_line: thread.original_line,
            start_line: thread.start_line,
            // Unknown values degrade to the new side, where every line except
            // a deletion lives, instead of making the entire review unusable.
            side: parse_side(&thread.diff_side).unwrap_or(Side::Right),
            start_side: thread.start_diff_side.as_deref().and_then(parse_side),
            is_file_level: thread.subject_type == "FILE",
            is_resolved: thread.is_resolved,
            is_outdated: thread.is_outdated,
            can_resolve: if thread.is_resolved {
                thread.viewer_can_unresolve
            } else {
                thread.viewer_can_resolve
            },
            comments: thread
                .comments
                .nodes
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

fn into_meta(response: Response) -> Result<Meta> {
    let pr = response
        .data
        .repository
        .and_then(|repository| repository.pull_request)
        .context("PR not found in graphql response")?;

    let threads: Vec<ReviewThread> = pr
        .review_threads
        .nodes
        .into_iter()
        .map(Into::into)
        .collect();

    Ok(Meta {
        reviews: reviews(pr.reviews.nodes, &threads),
        viewed: pr
            .files
            .nodes
            .into_iter()
            .filter(|file| file.viewer_viewed_state == "VIEWED")
            .map(|file| file.path.into())
            .collect(),
        pending_review: pr
            .pending_review
            .nodes
            .into_iter()
            .next()
            .map(|review| review.id.into()),
        pr: PullRequest {
            id: pr.id.into(),
            number: pr.number,
            title: pr.title,
            state: pr.state,
            is_draft: pr.is_draft,
            author: Author::login(pr.author),
            base_ref: pr.base_ref_name,
            head_ref: pr.head_ref_name,
            head_oid: pr.head_ref_oid.into(),
            body: pr.body,
            created_at: pr.created_at,
        },
        threads,
        discussion: pr.discussion.nodes.into_iter().map(Into::into).collect(),
        events: events(pr.timeline.nodes),
    })
}

fn events(nodes: Vec<WireEvent>) -> Vec<Event> {
    // GitHub closes a pull request as it merges it and files both. The merge
    // already says it, and nothing can close a merged pull request again.
    let mut has_merged = false;
    nodes
        .into_iter()
        .filter(|node| match node {
            WireEvent::MergedEvent { .. } => {
                has_merged = true;
                true
            }
            WireEvent::ClosedEvent { .. } => !has_merged,
            _ => true,
        })
        .map(Into::into)
        .collect()
}

pub fn meta(value: Value) -> Result<Meta> {
    let response =
        serde_json::from_value(value).context("unexpected graphql response")?;
    into_meta(response)
}

pub fn meta_bytes(bytes: &[u8]) -> Result<Meta> {
    let response =
        serde_json::from_slice(bytes).context("unexpected graphql response")?;
    into_meta(response)
}

#[derive(Deserialize)]
struct CommitsResponse {
    data: CommitsData,
}

#[derive(Deserialize)]
struct CommitsData {
    viewer: Author,
    repository: Option<CommitsRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitsRepository {
    pull_request: Option<CommitsPullRequest>,
}

#[derive(Deserialize)]
struct CommitsPullRequest {
    commits: Nodes<WirePullRequestCommit>,
    reviews: Nodes<WireSubmittedReview>,
}

#[derive(Deserialize)]
struct WirePullRequestCommit {
    commit: WireCommit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCommit {
    oid: String,
    message_headline: String,
    authored_date: String,
    author: Option<WireGitActor>,
    parents: Nodes<WireOid>,
}

#[derive(Deserialize)]
struct WireGitActor {
    name: Option<String>,
    user: Option<Author>,
}

impl WireGitActor {
    /// An author with no GitHub account is credited by the name in the commit.
    fn display(actor: Option<Self>) -> String {
        actor
            .and_then(|actor| actor.user.map(|user| user.login).or(actor.name))
            .unwrap_or_default()
    }
}

#[derive(Deserialize)]
struct WireOid {
    oid: String,
}

#[derive(Deserialize)]
struct WireSubmittedReview {
    state: String,
    author: Option<Author>,
    commit: Option<WireOid>,
}

impl From<WireCommit> for Commit {
    fn from(commit: WireCommit) -> Self {
        Self {
            oid: commit.oid.into(),
            parent: commit
                .parents
                .nodes
                .into_iter()
                .next()
                .map(|parent| parent.oid.into()),
            title: commit.message_headline,
            author: WireGitActor::display(commit.author),
            authored_at: commit.authored_date,
        }
    }
}

/// The viewer's newest submitted review names the commit they last read. A
/// pending one has not been read through yet.
pub fn commit_log(value: Value) -> Result<CommitLog> {
    let response: CommitsResponse =
        serde_json::from_value(value).context("unexpected graphql response")?;
    let viewer = response.data.viewer.login;
    let pr = response
        .data
        .repository
        .and_then(|repository| repository.pull_request)
        .context("PR not found in graphql response")?;

    let last_reviewed = pr
        .reviews
        .nodes
        .into_iter()
        .rev()
        .filter(|review| review.state != "PENDING")
        .filter(|review| {
            review.author.as_ref().is_some_and(|a| a.login == viewer)
        })
        .find_map(|review| review.commit)
        .map(|commit| commit.oid.into());

    Ok(CommitLog {
        commits: pr
            .commits
            .nodes
            .into_iter()
            .map(|node| node.commit.into())
            .collect(),
        last_reviewed,
    })
}

#[derive(Deserialize)]
struct Comparison {
    #[serde(default)]
    files: Vec<File>,
}

pub fn comparison(bytes: &[u8]) -> Result<Vec<ChangedFile>> {
    let comparison: Comparison = serde_json::from_slice(bytes)
        .context("unexpected /compare response shape")?;
    Ok(convert_files(comparison.files))
}

#[derive(Deserialize)]
struct AddThreadResponse {
    data: AddThreadData,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddThreadData {
    add_pull_request_review_thread: AddThreadPayload,
}

#[derive(Deserialize)]
struct AddThreadPayload {
    thread: WireAddedThread,
}

#[derive(Deserialize)]
struct WireAddedThread {
    comments: Nodes<WireAddedComment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireAddedComment {
    id: String,
    pull_request_review: WireReview,
}

pub fn added_thread(value: Value) -> Result<AddedThread> {
    let payload: AddThreadResponse = serde_json::from_value(value)
        .context("unexpected addPullRequestReviewThread response")?;
    let comment = payload
        .data
        .add_pull_request_review_thread
        .thread
        .comments
        .nodes
        .into_iter()
        .next()
        .context("draft came back with no comment")?;

    Ok(AddedThread {
        review: comment.pull_request_review.id.into(),
        comment: comment.id.into(),
    })
}

const fn side(side: Side) -> &'static str {
    match side {
        Side::Left => "LEFT",
        Side::Right => "RIGHT",
    }
}

/// Serializes one typed draft at the last possible moment.
pub fn thread_variables(thread: NewThread) -> Value {
    let mut input = match thread.parent {
        Parent::Review(id) => json!({ "pullRequestReviewId": &*id }),
        Parent::PullRequest(id) => json!({ "pullRequestId": &*id }),
    };

    input["path"] = thread.path.to_string().into();
    input["body"] = thread.body.into();

    let Some(anchor) = thread.anchor else {
        input["subjectType"] = "FILE".into();
        return json!({ "input": input });
    };

    input["subjectType"] = "LINE".into();
    input["line"] = anchor.end_line.into();
    input["side"] = side(anchor.side).into();

    if anchor.is_multiline() {
        input["startLine"] = anchor.start_line.into();
        input["startSide"] = side(anchor.start_side).into();
    }

    json!({ "input": input })
}

const fn event_name(event: ReviewEvent) -> &'static str {
    match event {
        ReviewEvent::Comment => "COMMENT",
        ReviewEvent::Approve => "APPROVE",
        ReviewEvent::RequestChanges => "REQUEST_CHANGES",
    }
}

/// Serializes either kind of review target without making application state
/// carry GraphQL field names.
pub fn review_variables(
    parent: Parent,
    event: ReviewEvent,
    body: String,
) -> Value {
    let mut input = match parent {
        Parent::Review(id) => json!({ "pullRequestReviewId": &*id }),
        Parent::PullRequest(id) => json!({ "pullRequestId": &*id }),
    };

    input["event"] = event_name(event).into();
    if !body.is_empty() {
        input["body"] = body.into();
    }

    json!({ "input": input })
}

#[cfg(test)]
mod tests {
    use super::*;
    use prtui_core::{Anchor, LineKind};

    fn response(pull_request: &Value) -> Value {
        json!({ "data": { "repository": { "pullRequest": pull_request } } })
    }

    fn pull_request(threads: &Value) -> Value {
        json!({
            "id": "PR_1",
            "number": 9000,
            "title": "A change",
            "state": "OPEN",
            "isDraft": false,
            "author": { "login": "tale" },
            "baseRefName": "trunk",
            "headRefName": "work",
            "headRefOid": "cafe1234",
            "body": "",
            "files": { "nodes": [] },
            "pendingReview": { "nodes": [] },
            "reviewThreads": { "nodes": threads },
            "discussion": { "nodes": [] },
            "reviews": { "nodes": [] },
            "timeline": { "nodes": [] },
        })
    }

    #[test]
    fn timeline_items_become_events_without_the_close_a_merge_files() {
        let at = |kind: &str, id: &str, extra: Value| {
            let mut node = json!({
                "__typename": kind, "id": id,
                "createdAt": "2024-04-29T16:15:49Z",
                "actor": { "login": "bob" },
            });
            node.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            node
        };
        let mut pr = pull_request(&json!([]));
        pr["timeline"] = json!({ "nodes": [
            {
                "__typename": "PullRequestCommit", "id": "PURC_1",
                "commit": {
                    "abbreviatedOid": "2d91040", "messageHeadline": "first",
                    "committedDate": "2024-04-25T13:28:49Z",
                    "author": { "name": "Alice Example", "user": null },
                },
            },
            at("ReviewRequestedEvent", "RRE_1", json!({
                "requestedReviewer": { "__typename": "Team", "combinedSlug": "cli/maintainers" },
            })),
            at("LabeledEvent", "LE_1", json!({ "label": { "name": "bug" } })),
            at("HeadRefForcePushedEvent", "HRFP_1", json!({
                "beforeCommit": { "abbreviatedOid": "aaa1111" },
                "afterCommit": { "abbreviatedOid": "bbb2222" },
            })),
            at("ClosedEvent", "CE_1", json!({})),
            at("ReopenedEvent", "REE_1", json!({})),
            at("MergedEvent", "ME_1", json!({
                "mergeRefName": "trunk", "commit": { "abbreviatedOid": "ccc3333" },
            })),
            at("ClosedEvent", "CE_2", json!({ "actor": null })),
        ] });

        let events = meta(response(&pr)).unwrap().events;
        let shown: Vec<(&str, &str, String)> = events
            .iter()
            .map(|event| {
                let what = match &event.kind {
                    EventKind::Commits { count, commits } => format!(
                        "{count}: {} {}",
                        commits[0].oid, commits[0].title
                    ),
                    EventKind::Other(text) => text.clone(),
                };
                (&*event.id, event.actor.as_str(), what)
            })
            .collect();

        assert_eq!(
            shown,
            [
                ("PURC_1", "Alice Example", "1: 2d91040 first".to_owned()),
                (
                    "RRE_1",
                    "bob",
                    "requested a review from @cli/maintainers".to_owned()
                ),
                ("LE_1", "bob", "added the bug label".to_owned()),
                (
                    "HRFP_1",
                    "bob",
                    "force-pushed from aaa1111 to bbb2222".to_owned()
                ),
                ("CE_1", "bob", "closed this".to_owned()),
                ("REE_1", "bob", "reopened this".to_owned()),
                ("ME_1", "bob", "merged commit ccc3333 into trunk".to_owned()),
            ]
        );
        assert_eq!(events[0].created_at, "2024-04-25T13:28:49Z");
    }

    #[test]
    fn renamed_files_keep_the_original_path() {
        let parsed = file_page(br#"[
            {"filename":"new.rs","previous_filename":"old.rs","status":"renamed","additions":0,"deletions":0},
            {"filename":"other.rs","status":"modified","additions":1,"deletions":0,"patch":"@@ -0,0 +1 @@\n+new"}
        ]"#).unwrap();
        assert_eq!(parsed[0].path.as_ref(), "new.rs");
        assert_eq!(parsed[0].previous_path.as_deref(), Some("old.rs"));
        assert!(parsed[1].previous_path.is_none());
    }

    #[test]
    fn a_line_thread_is_serialized_only_at_the_wire_boundary() {
        let variables = thread_variables(NewThread {
            parent: Parent::Review("PRR_1".into()),
            path: "src/main.rs".into(),
            body: "rewrite this".into(),
            anchor: Some(Anchor {
                start_line: 2,
                start_side: Side::Left,
                end_line: 4,
                side: Side::Right,
            }),
        });
        let input = &variables["input"];

        assert_eq!(input["pullRequestReviewId"], "PRR_1");
        assert_eq!(input["path"], "src/main.rs");
        assert_eq!(input["body"], "rewrite this");
        assert_eq!(input["subjectType"], "LINE");
        assert_eq!(input["startLine"], 2);
        assert_eq!(input["startSide"], "LEFT");
        assert_eq!(input["line"], 4);
        assert_eq!(input["side"], "RIGHT");
    }

    #[test]
    fn a_file_thread_has_no_line_fields() {
        let variables = thread_variables(NewThread {
            parent: Parent::PullRequest("PR_1".into()),
            path: "README.md".into(),
            body: "whole-file note".into(),
            anchor: None,
        });
        let input = &variables["input"];

        assert_eq!(input["pullRequestId"], "PR_1");
        assert_eq!(input["subjectType"], "FILE");
        assert!(input.get("line").is_none());
        assert!(input.get("side").is_none());
    }

    /// The diff endpoint is only reached for the files `/files` left empty, so
    /// what it hands back has to survive being cut apart by path — including a
    /// hunk line that looks like a header, and the `/dev/null` side of a file
    /// that was added or deleted.
    #[test]
    fn a_full_diff_yields_a_patch_for_each_file_asked_for() {
        let diff = "\
diff --git a/src/skipped.rs b/src/skipped.rs
index 1111111..2222222 100644
--- a/src/skipped.rs
+++ b/src/skipped.rs
@@ -1,2 +1,2 @@
-gone
+here
diff --git a/src/huge.rs b/src/huge.rs
index 3333333..4444444 100644
--- a/src/huge.rs
+++ b/src/huge.rs
@@ -10,3 +10,3 @@ fn context() {
 kept
--- a/not/a/header
+++ b/not/a/header
diff --git a/src/added.rs b/src/added.rs
new file mode 100644
index 0000000..5555555
--- /dev/null
+++ b/src/added.rs
@@ -0,0 +1,1 @@
+fresh
diff --git a/src/gone.rs b/src/gone.rs
deleted file mode 100644
index 6666666..0000000
--- a/src/gone.rs
+++ /dev/null
@@ -1,1 +0,0 @@
-old
";
        let wanted =
            HashSet::from(["src/huge.rs", "src/added.rs", "src/gone.rs"]);
        let patches = split_diff(diff, &wanted);

        assert_eq!(patches.len(), 3);
        assert!(!patches.contains_key("src/skipped.rs"));

        let huge = &patches["src/huge.rs"];
        assert_eq!(huge.len(), 4);
        assert_eq!(huge[0].kind, LineKind::Hunk);
        assert_eq!(huge[1].text, "kept");
        assert_eq!(huge[1].new_line, Some(10));
        // The one that reads as a header: a removed line whose own text starts
        // with `--`, and the added line under it.
        assert_eq!(huge[2].kind, LineKind::Removed);
        assert_eq!(huge[2].text, "-- a/not/a/header");
        assert_eq!(huge[3].kind, LineKind::Added);
        assert_eq!(huge[3].text, "++ b/not/a/header");

        assert_eq!(patches["src/added.rs"][1].text, "fresh");
        assert_eq!(patches["src/gone.rs"][1].kind, LineKind::Removed);
        assert_eq!(patches["src/gone.rs"][1].old_line, Some(1));
    }

    #[test]
    fn only_a_file_with_changes_and_no_lines_is_a_withheld_patch() {
        let file = |additions, deletions, lines: Vec<DiffLine>| ChangedFile {
            previous_path: None,
            path: "src/state.zig".into(),
            status: "modified".into(),
            additions,
            deletions,
            lines,
        };
        let line = DiffLine {
            kind: LineKind::Added,
            text: "x".into(),
            old_line: None,
            new_line: Some(1),
        };

        assert!(file(6187, 0, vec![]).is_patch_withheld());
        assert!(file(0, 551, vec![]).is_patch_withheld());
        // A binary, mode-only or pure-rename change: nothing was withheld.
        assert!(!file(0, 0, vec![]).is_patch_withheld());
        assert!(!file(1, 0, vec![line]).is_patch_withheld());
    }

    #[test]
    fn a_bare_approval_omits_the_body() {
        let variables = review_variables(
            Parent::PullRequest("PR_1".into()),
            ReviewEvent::Approve,
            String::new(),
        );
        let input = &variables["input"];

        assert_eq!(input["pullRequestId"], "PR_1");
        assert_eq!(input["event"], "APPROVE");
        assert!(input.get("body").is_none());
    }

    #[test]
    fn a_repository_that_is_not_there_says_so() {
        let empty = json!({ "data": { "repository": null } });
        let error = meta(empty).unwrap_err().to_string();

        assert!(error.contains("PR not found"), "{error}");
    }

    #[test]
    fn nullable_schema_fields_still_parse() {
        let threads = json!([{
            "id": "PRRT_1",
            "path": "src/main.rs",
            "subjectType": "LINE",
            "line": null,
            "originalLine": 12,
            "startLine": null,
            "diffSide": "LEFT",
            "startDiffSide": null,
            "isResolved": false,
            "isOutdated": true,
            "viewerCanResolve": true,
            "viewerCanUnresolve": false,
            "comments": { "nodes": [
                { "id": "PRRC_1", "state": "SUBMITTED", "fullDatabaseId": "1234", "author": null, "body": "hi", "createdAt": "now" },
                { "id": "PRRC_2", "state": "SUBMITTED", "fullDatabaseId": 5678, "author": { "login": "tale" }, "body": "ho", "createdAt": "now" },
            ] },
        }]);

        let parsed = meta(response(&pull_request(&threads))).unwrap();
        let thread = &parsed.threads[0];

        assert_eq!(thread.side, Side::Left);
        assert_eq!(thread.start_side, None);
        assert_eq!(thread.anchor_line(), Some(12));
        assert_eq!(thread.comments[0].author, "");
        assert!(!thread.is_pending());
        assert_eq!(thread.reply_target().as_deref(), Some("1234"));
        assert_eq!(thread.comments[1].reply_target.as_deref(), Some("5678"));
    }

    #[test]
    fn thread_replies_do_not_count_as_reviews() {
        let review = |id: &str, state: &str, body: &str| {
            json!({
                "id": id, "state": state, "author": { "login": "alice" },
                "body": body, "submittedAt": "2026-09-03T20:04:55Z",
                "comments": { "totalCount": 1 },
            })
        };
        let comment = |id: &str, review: &str| {
            json!({
                "id": id, "state": "SUBMITTED", "fullDatabaseId": "1",
                "author": { "login": "alice" }, "body": "hi",
                "createdAt": "now", "pullRequestReview": { "id": review },
            })
        };
        let threads = json!([{
            "id": "PRRT_1",
            "path": "src/main.rs",
            "subjectType": "LINE",
            "line": 12,
            "originalLine": 12,
            "startLine": null,
            "diffSide": "RIGHT",
            "startDiffSide": null,
            "isResolved": false,
            "isOutdated": false,
            "viewerCanResolve": true,
            "viewerCanUnresolve": false,
            "comments": { "nodes": [
                comment("PRRC_1", "PRR_5"),
                comment("PRRC_2", "PRR_2"),
            ] },
        }]);
        let mut pr = pull_request(&threads);
        pr["reviews"] = json!({ "nodes": [
            review("PRR_1", "CHANGES_REQUESTED", ""),
            review("PRR_2", "COMMENTED", ""),
            review("PRR_3", "COMMENTED", "a few nits"),
            review("PRR_4", "APPROVED", ""),
            review("PRR_5", "COMMENTED", ""),
        ] });

        let parsed = meta(response(&pr)).unwrap();
        let ids: Vec<&str> =
            parsed.reviews.iter().map(|review| &*review.id).collect();

        // PRR_5 started the thread, so it is kept for the thread to sit under.
        assert_eq!(ids, ["PRR_1", "PRR_3", "PRR_4", "PRR_5"]);
        assert_eq!(
            parsed.threads[0].comments[1].review.as_deref(),
            Some("PRR_2")
        );
    }

    #[test]
    fn a_pending_thread_names_itself_and_its_review() {
        let threads = json!([{
            "id": "PRRT_2",
            "path": "src/main.rs",
            "subjectType": "FILE",
            "line": null,
            "originalLine": null,
            "startLine": null,
            "diffSide": "RIGHT",
            "startDiffSide": null,
            "isResolved": false,
            "isOutdated": false,
            "viewerCanResolve": false,
            "viewerCanUnresolve": false,
            "comments": { "nodes": [
                { "id": "PRRC_3", "state": "PENDING", "fullDatabaseId": null, "author": { "login": "tale" }, "body": "wip", "createdAt": "now" },
            ] },
        }]);

        let mut pr = pull_request(&threads);
        pr["pendingReview"] = json!({ "nodes": [{ "id": "PRR_1" }] });

        let parsed = meta(response(&pr)).unwrap();

        assert_eq!(parsed.pending_review.as_deref(), Some("PRR_1"));
        assert!(parsed.threads[0].is_pending());
        assert!(parsed.threads[0].is_file_level);
        assert_eq!(&*parsed.threads[0].comments[0].id, "PRRC_3");
    }

    #[test]
    fn the_last_reviewed_commit_is_the_viewers_newest_submitted_review() {
        let commit = |oid: &str, parent: &str| {
            json!({ "commit": {
                "oid": oid,
                "messageHeadline": format!("commit {oid}"),
                "authoredDate": "2026-09-24T10:00:00Z",
                "author": { "name": "Tale", "user": { "login": "tale" } },
                "parents": { "nodes": [{ "oid": parent }] },
            }})
        };
        let review = |state: &str, login: &str, oid: &str| {
            json!({
                "state": state,
                "author": { "login": login },
                "commit": { "oid": oid },
            })
        };
        let value = json!({ "data": {
            "viewer": { "login": "me" },
            "repository": { "pullRequest": {
                "commits": { "nodes": [commit("a", "base"), commit("b", "a")] },
                "reviews": { "nodes": [
                    review("COMMENTED", "me", "a"),
                    review("APPROVED", "someone", "b"),
                    review("PENDING", "me", "b"),
                ]},
            }},
        }});

        let log = commit_log(value).unwrap();

        assert_eq!(log.last_reviewed.as_deref(), Some("a"));
        assert_eq!(log.commits.len(), 2);
        assert_eq!(log.commits[1].parent.as_deref(), Some("a"));
        assert_eq!(log.commits[0].author, "tale");
    }
}
