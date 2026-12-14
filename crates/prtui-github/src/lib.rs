use crate::url::escape_path;
use anyhow::{Context, Result, bail};
use prtui_core::Provider;
use prtui_core::{
    AddedThread, ChangedFile, Changes, Check, CheckState, CommitLog, Meta,
    NewThread, Parent, PullRequestList, PullRequestListItem,
    PullRequestListScope, PullRequestOverview, Repo, ReviewEvent,
    ReviewRequest, ReviewStatus, Reviewer, Summary, Threads, Verdict,
};
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::Arc;
use ureq::http::Uri;

mod codeowners;
mod detection;
mod transport;
mod url;
mod wire;

use transport::{
    Retry, check, get, graphql, next_page, post, token, write_token,
};

/// The events the conversation tab lists. Cross-references, assignments and
/// the like are left out: GitHub shows them, but they say little about how the
/// change itself got here.
macro_rules! timeline {
    ($args:literal) => {
        concat!(
            "timeline: timelineItems(", $args, " itemTypes:[",
            "PULL_REQUEST_COMMIT, HEAD_REF_FORCE_PUSHED_EVENT, ",
            "LABELED_EVENT, UNLABELED_EVENT, ",
            "REVIEW_REQUESTED_EVENT, REVIEW_REQUEST_REMOVED_EVENT, ",
            "RENAMED_TITLE_EVENT, BASE_REF_CHANGED_EVENT, ",
            "READY_FOR_REVIEW_EVENT, CONVERT_TO_DRAFT_EVENT, ",
            "MERGED_EVENT, CLOSED_EVENT, REOPENED_EVENT]) {
        pageInfo { hasNextPage endCursor }
        nodes {
          __typename
          ... on PullRequestCommit { id commit { abbreviatedOid messageHeadline committedDate author { name user { login } } } }
          ... on HeadRefForcePushedEvent { id createdAt actor { login } beforeCommit { abbreviatedOid } afterCommit { abbreviatedOid } }
          ... on LabeledEvent { id createdAt actor { login } label { name } }
          ... on UnlabeledEvent { id createdAt actor { login } label { name } }
          ... on ReviewRequestedEvent { id createdAt actor { login } requestedReviewer { __typename ... on User { login } ... on Bot { login } ... on Mannequin { login } ... on Team { combinedSlug } } }
          ... on ReviewRequestRemovedEvent { id createdAt actor { login } requestedReviewer { __typename ... on User { login } ... on Bot { login } ... on Mannequin { login } ... on Team { combinedSlug } } }
          ... on RenamedTitleEvent { id createdAt actor { login } previousTitle currentTitle }
          ... on BaseRefChangedEvent { id createdAt actor { login } previousRefName currentRefName }
          ... on ReadyForReviewEvent { id createdAt actor { login } }
          ... on ConvertToDraftEvent { id createdAt actor { login } }
          ... on MergedEvent { id createdAt actor { login } mergeRefName commit { abbreviatedOid } }
          ... on ClosedEvent { id createdAt actor { login } }
          ... on ReopenedEvent { id createdAt actor { login } }
        }
      }"
        )
    };
}

/// The first page of every connection the review needs.
///
/// A connection GitHub caps at 100 arrives short of the whole review, so each
/// one carries the cursor that reads the rest. Most reviews fit in one page and
/// pay for exactly this one round trip; see [`complete_meta`] for the overflow.
const THREADS_QUERY: &str = concat!(
    r"
query($owner:String!, $repo:String!, $number:Int!) {
  repository(owner:$owner, name:$repo) {
    pullRequest(number:$number) {
      id number title state isDraft additions deletions changedFiles
      author { login }
      baseRefName headRefName headRefOid body createdAt
      files(first:100) {
        pageInfo { hasNextPage endCursor }
        nodes { path viewerViewedState }
      }
      pendingReview: reviews(first:1, states:[PENDING]) { nodes { id } }
      reviews(last:100, states:[APPROVED, CHANGES_REQUESTED, COMMENTED]) {
        nodes { id fullDatabaseId state author { login } body submittedAt comments { totalCount } }
      }
      discussion: comments(first:100) {
        pageInfo { hasNextPage endCursor }
        nodes { id fullDatabaseId author { login } body createdAt }
      }
      reviewThreads(first:100) {
        pageInfo { hasNextPage endCursor }
        nodes {
          id isResolved isOutdated viewerCanResolve viewerCanUnresolve path subjectType
          line originalLine diffSide startLine startDiffSide
          comments(first:100) {
            pageInfo { hasNextPage endCursor }
            nodes { id fullDatabaseId state author { login } body createdAt pullRequestReview { id } }
          }
        }
      }
      ",
    timeline!("first:100,"),
    r"
    }
  }
}
"
);

/// The later pages, one query per connection.
///
/// Each answers with the same field under the same path as [`THREADS_QUERY`],
/// so a page merges onto the first one without knowing which query fetched it.
const MORE_FILES_QUERY: &str = r"
query($owner:String!, $repo:String!, $number:Int!, $after:String!) {
  repository(owner:$owner, name:$repo) {
    pullRequest(number:$number) {
      files(first:100, after:$after) {
        pageInfo { hasNextPage endCursor }
        nodes { path viewerViewedState }
      }
    }
  }
}
";

const MORE_TIMELINE_QUERY: &str = concat!(
    r"
query($owner:String!, $repo:String!, $number:Int!, $after:String!) {
  repository(owner:$owner, name:$repo) {
    pullRequest(number:$number) {
      ",
    timeline!("first:100, after:$after,"),
    r"
    }
  }
}
"
);

const MORE_DISCUSSION_QUERY: &str = r"
query($owner:String!, $repo:String!, $number:Int!, $after:String!) {
  repository(owner:$owner, name:$repo) {
    pullRequest(number:$number) {
      discussion: comments(first:100, after:$after) {
        pageInfo { hasNextPage endCursor }
        nodes { id fullDatabaseId author { login } body createdAt }
      }
    }
  }
}
";

/// Later threads are listed by id alone, since GitHub works out where each one
/// sits in the diff on every request. Whole threads are then read side by side.
const MORE_THREAD_IDS_QUERY: &str = r"
query($owner:String!, $repo:String!, $number:Int!, $after:String!) {
  repository(owner:$owner, name:$repo) {
    pullRequest(number:$number) {
      reviewThreads(first:100, after:$after) {
        pageInfo { hasNextPage endCursor }
        nodes { id }
      }
    }
  }
}
";

const THREADS_BY_ID_QUERY: &str = r"
query($ids:[ID!]!) {
  nodes(ids:$ids) {
    ... on PullRequestReviewThread {
      id isResolved isOutdated viewerCanResolve viewerCanUnresolve path subjectType
      line originalLine diffSide startLine startDiffSide
      comments(first:100) {
        pageInfo { hasNextPage endCursor }
        nodes { id fullDatabaseId state author { login } body createdAt pullRequestReview { id } }
      }
    }
  }
}
";

const THREAD_CONCURRENCY: usize = 8;

/// A thread's comments are addressed by the thread rather than by the pull
/// request, since that is the only way to name one connection out of a hundred.
const MORE_THREAD_COMMENTS_QUERY: &str = r"
query($id:ID!, $after:String!) {
  node(id:$id) {
    ... on PullRequestReviewThread {
      comments(first:100, after:$after) {
        pageInfo { hasNextPage endCursor }
        nodes { id fullDatabaseId state author { login } body createdAt pullRequestReview { id } }
      }
    }
  }
}
";

/// Commits oldest first, and the viewer's reviews so the one they last
/// submitted can be found. The last hundred reviews reach back far enough.
const COMMITS_QUERY: &str = r"
query($owner:String!, $repo:String!, $number:Int!) {
  viewer { login }
  repository(owner:$owner, name:$repo) {
    pullRequest(number:$number) {
      commits(first:100) {
        pageInfo { hasNextPage endCursor }
        nodes {
          commit {
            oid messageHeadline authoredDate
            author { name user { login } }
            parents(first:1) { nodes { oid } }
          }
        }
      }
      reviews(last:100) {
        nodes { state author { login } commit { oid } }
      }
    }
  }
}
";

const MORE_COMMITS_QUERY: &str = r"
query($owner:String!, $repo:String!, $number:Int!, $after:String!) {
  repository(owner:$owner, name:$repo) {
    pullRequest(number:$number) {
      commits(first:100, after:$after) {
        pageInfo { hasNextPage endCursor }
        nodes {
          commit {
            oid messageHeadline authoredDate
            author { name user { login } }
            parents(first:1) { nodes { oid } }
          }
        }
      }
    }
  }
}
";

/// Opens the pending review as a side effect when the pull request has none,
/// which is how a first draft creates one without a round trip of its own.
const ADD_THREAD_MUTATION: &str = r"
mutation($input:AddPullRequestReviewThreadInput!) {
  addPullRequestReviewThread(input:$input) {
    thread {
      id
      comments(first:1) { nodes { id pullRequestReview { id } } }
    }
  }
}
";

const UPDATE_COMMENT_MUTATION: &str = r"
mutation($id:ID!, $body:String!) {
  updatePullRequestReviewComment(input:{pullRequestReviewCommentId:$id, body:$body}) {
    pullRequestReviewComment { id }
  }
}
";

const DELETE_COMMENT_MUTATION: &str = r"
mutation($id:ID!) {
  deletePullRequestReviewComment(input:{id:$id}) {
    pullRequestReviewComment { id }
  }
}
";

const SUBMIT_REVIEW_MUTATION: &str = r"
mutation($input:SubmitPullRequestReviewInput!) {
  submitPullRequestReview(input:$input) { pullRequestReview { id state } }
}
";

/// A verdict with no drafts under it has no pending review to publish, so it
/// files and submits one in a single call.
const CREATE_REVIEW_MUTATION: &str = r"
mutation($input:AddPullRequestReviewInput!) {
  addPullRequestReview(input:$input) { pullRequestReview { id state } }
}
";

/// Summary facts, plus prose when the caller has no metadata of its own.
/// Thread counts stay capped and say `100+`; overview discussion is paginated.
const SUMMARY_QUERY: &str = r"
query($owner:String!, $repo:String!, $number:Int!, $includeProse:Boolean!) {
  repository(owner:$owner, name:$repo) {
    pullRequest(number:$number) {
      additions deletions changedFiles updatedAt isDraft reviewDecision
      author { login }
      baseRefName headRefName
      files(first:100) {
        pageInfo { hasNextPage endCursor }
        nodes { path }
      }
      body @include(if:$includeProse)
      comments { totalCount }
      discussion: comments(first:100) @include(if:$includeProse) {
        pageInfo { hasNextPage endCursor }
        nodes { id fullDatabaseId author { login } body createdAt }
      }
      reviews(last:100, states:[APPROVED, CHANGES_REQUESTED, COMMENTED]) @include(if:$includeProse) {
        nodes { id fullDatabaseId state author { login } body submittedAt comments { totalCount } }
      }
      reviewRequests(first:100) {
        nodes {
          requestedReviewer {
            __typename
            ... on User { login }
            ... on Bot { login }
            ... on Mannequin { login }
            ... on Team { combinedSlug }
          }
        }
      }
      latestReviews(first:100) { nodes { state author { login } } }
      reviewThreads(first:100) {
        totalCount
        nodes { isResolved }
      }
      commits(last:1) {
        nodes {
          commit {
            statusCheckRollup {
              contexts(first:100) {
                nodes {
                  __typename
                  ... on CheckRun { name status conclusion }
                  ... on StatusContext { context state }
                }
              }
            }
          }
        }
      }
    }
  }
}
";

const LISTING_ROW_FRAGMENT: &str = r"
fragment ListingRow on PullRequest {
  id number title isDraft updatedAt
  author { login }
}
";

const LISTING_DETAILS_FRAGMENT: &str = r"
fragment ListingDetails on PullRequest {
  reviewDecision additions deletions
}
";

const REPOSITORY_PULL_REQUESTS_QUERY: &str = r"
query($owner:String!, $repo:String!) {
  viewer { login }
  repository(owner:$owner, name:$repo) {
    pullRequests(
      first:100
      states:OPEN
      orderBy:{field:UPDATED_AT,direction:DESC}
    ) {
      nodes {
        ...ListingRow
        reviewRequests(first:100) {
          nodes {
            requestedReviewer {
              __typename
              ... on User { login }
              ... on Bot { login }
              ... on Mannequin { login }
              ... on Team { combinedSlug }
            }
          }
        }
      }
    }
  }
}
";

const USER_PULL_REQUESTS_QUERY: &str = r"
query($endCursor:String) {
  viewer {
    pullRequests(
      first:100
      after:$endCursor
      states:OPEN
      orderBy:{field:UPDATED_AT,direction:DESC}
    ) {
      nodes {
        ...ListingRow
        repository { nameWithOwner }
      }
      pageInfo { hasNextPage endCursor }
    }
  }
}
";

const RESOLVE_MUTATION: &str = r"
mutation($id:ID!) {
  resolveReviewThread(input:{threadId:$id}) { thread { id isResolved } }
}
";

const UNRESOLVE_MUTATION: &str = r"
mutation($id:ID!) {
  unresolveReviewThread(input:{threadId:$id}) { thread { id isResolved } }
}
";

const MARK_VIEWED_MUTATION: &str = r"
mutation($id:ID!, $path:String!) {
  markFileAsViewed(input:{pullRequestId:$id, path:$path}) { clientMutationId }
}
";

const UNMARK_VIEWED_MUTATION: &str = r"
mutation($id:ID!, $path:String!) {
  unmarkFileAsViewed(input:{pullRequestId:$id, path:$path}) { clientMutationId }
}
";

const JSON_ACCEPT: &str = "application/vnd.github+json";
const API_LIMIT: u64 = 64 * 1024 * 1024;

/// Serves a blob as itself rather than as base64 inside a JSON envelope.
const RAW_ACCEPT: &str = "application/vnd.github.raw";

/// Serves a pull request as one unified diff, with no per-file size cap.
const DIFF_ACCEPT: &str = "application/vnd.github.diff";

/// A file big enough to exceed this is not one anybody expands into a terminal
/// pane, and holding it would cost more than the diff it decorates.
const BLOB_LIMIT: u64 = 8 * 1024 * 1024;

const STATUS_URL: &str = "https://www.githubstatus.com/api/v2/components.json";

/// The two components a review rides on. A degraded Actions or Pages says
/// nothing about why a diff would not load, and naming it would only mislead.
const STATUS_COMPONENTS: [&str; 2] = ["API Requests", "Pull Requests"];

/// GitHub's implementation of the code-review provider boundary.
#[derive(Clone, Copy, Debug, Default)]
pub struct GitHub;

fn parse_repo(slug: &str) -> Result<Repo> {
    let parts: Vec<&str> =
        slug.trim().split('/').filter(|s| !s.is_empty()).collect();

    let (host, owner, name) = match parts.as_slice() {
        [owner, name] => (None, *owner, *name),
        [host, owner, name] => (Some(host.to_string()), *owner, *name),
        _ => bail!("expected [HOST/]OWNER/REPO, got {slug}"),
    };

    Ok(Repo {
        host,
        namespace: owner.to_string(),
        name: name.to_string(),
    })
}

fn enterprise_host(repo: &Repo) -> Option<&str> {
    repo.host
        .as_deref()
        .filter(|host| !host.eq_ignore_ascii_case("github.com"))
}

fn rest_url(repo: &Repo, path: &str) -> String {
    match enterprise_host(repo) {
        Some(host) => format!("https://{host}/api/v3{path}"),
        None => format!("https://api.github.com{path}"),
    }
}

fn web_url(repo: &Repo) -> String {
    let host = repo.host.as_deref().unwrap_or("github.com");

    format!("https://{host}/{}/{}", repo.namespace, repo.name)
}

fn graphql_url(repo: &Repo) -> String {
    match enterprise_host(repo) {
        Some(host) => format!("https://{host}/api/graphql"),
        None => "https://api.github.com/graphql".to_string(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePullRequest {
    #[serde(default)]
    id: String,
    number: u32,
    title: String,
    author: Option<WireLogin>,
    is_draft: bool,
    updated_at: String,
    additions: Option<u32>,
    deletions: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_cli_review_decision")]
    review_decision: Option<ReviewDecision>,
    review_requests: Option<WireNodes<WireReviewRequest>>,
}

#[derive(Default)]
struct Viewer {
    login: String,
    // `org/slug`, the way GitHub's `combinedSlug` spells them.
    teams: HashSet<String>,
}

#[derive(Deserialize)]
struct WireTeam {
    slug: String,
    organization: WireLogin,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireUserPullRequest {
    #[serde(flatten)]
    pull: WirePullRequest,
    repository: WireRepository,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRepository {
    name_with_owner: String,
}

#[derive(Deserialize)]
struct WireUserPullRequestPage {
    data: WireUserPullRequestData,
}

#[derive(Deserialize)]
struct WireUserPullRequestData {
    viewer: WireUserPullRequests,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireUserPullRequests {
    pull_requests: WireUserPullRequestConnection,
}

#[derive(Deserialize)]
struct WireUserPullRequestConnection {
    nodes: Vec<WireUserPullRequest>,
}

/// The summary response, deserialized rather than hand-walked so a field the
/// API stops sending fails the parse instead of counting as zero.
#[derive(Deserialize)]
struct WireSummaryResponse {
    data: WireSummaryData,
}

#[derive(Deserialize)]
struct WireSummaryData {
    repository: Option<WireSummaryRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSummaryRepository {
    pull_request: Option<WireSummary>,
}

#[derive(Deserialize)]
struct WireOverviewResponse {
    data: WireOverviewData,
}

#[derive(Deserialize)]
struct WireOverviewData {
    repository: Option<WireOverviewRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireOverviewRepository {
    pull_request: Option<WireOverview>,
}

#[derive(Deserialize)]
struct WireOverview {
    body: String,
    discussion: WireNodes<wire::WireDiscussionComment>,
    reviews: WireNodes<wire::WirePastReview>,
}

#[derive(Deserialize)]
struct WireNodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireTotal {
    total_count: u32,
}

#[derive(Deserialize)]
struct WireLogin {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSummary {
    additions: u32,
    deletions: u32,
    changed_files: u32,
    updated_at: String,
    is_draft: bool,
    review_decision: Option<ReviewDecision>,
    author: Option<WireLogin>,
    base_ref_name: String,
    head_ref_name: String,
    comments: WireTotal,
    review_requests: WireNodes<WireReviewRequest>,
    latest_reviews: Option<WireNodes<WireLatestReview>>,
    review_threads: WireSummaryThreads,
    commits: WireNodes<WireSummaryCommit>,
}

#[derive(Deserialize)]
struct WireBranchRule {
    #[serde(rename = "type")]
    kind: String,
    parameters: Option<WireBranchRuleParameters>,
}

#[derive(Deserialize)]
struct WireBranchRuleParameters {
    required_approving_review_count: Option<u32>,
}

#[derive(Deserialize)]
struct WireLatestReview {
    state: String,
    author: Option<WireLogin>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireReviewRequest {
    requested_reviewer: Option<WireRequestedReviewer>,
}

/// A review can be asked of a person, of a bot, or of a whole team, and the
/// three name themselves differently.
#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum WireRequestedReviewer {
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
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSummaryThreads {
    total_count: u32,
    nodes: Vec<WireSummaryThread>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSummaryThread {
    is_resolved: bool,
}

#[derive(Deserialize)]
struct WireSummaryCommit {
    commit: WireRollupHolder,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRollupHolder {
    status_check_rollup: Option<WireRollup>,
}

#[derive(Deserialize)]
struct WireRollup {
    contexts: WireNodes<WireContext>,
}

/// A rollup mixes the checks an app reports with the statuses a commit carries,
/// and the two spell both their name and their verdict differently.
#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum WireContext {
    CheckRun {
        name: String,
        status: String,
        conclusion: Option<String>,
    },
    StatusContext {
        context: String,
        state: String,
    },
    #[serde(other)]
    Other,
}

/// Failing checks first, then whatever is still running: a reader deciding
/// whether to review reads the top of the list and stops.
fn read_checks(contexts: Vec<WireContext>) -> Vec<Check> {
    let mut checks: Vec<Check> = contexts
        .into_iter()
        .filter_map(|context| match context {
            WireContext::CheckRun {
                name,
                status,
                conclusion,
            } => {
                let state = if status == "COMPLETED" {
                    match conclusion.as_deref() {
                        Some("SUCCESS") => CheckState::Passed,
                        Some("SKIPPED" | "NEUTRAL") => CheckState::Skipped,
                        _ => CheckState::Failed,
                    }
                } else {
                    CheckState::Running
                };

                Some(Check { name, state })
            }
            WireContext::StatusContext { context, state } => {
                let state = match state.as_str() {
                    "SUCCESS" => CheckState::Passed,
                    "PENDING" | "EXPECTED" => CheckState::Running,
                    _ => CheckState::Failed,
                };

                Some(Check {
                    name: context,
                    state,
                })
            }
            WireContext::Other => None,
        })
        .collect();

    checks.sort_by(|left, right| {
        left.state
            .cmp(&right.state)
            .then(left.name.cmp(&right.name))
    });

    checks
}

/// Everyone who has answered, then everyone still being waited on. A team is
/// listed as the team: nobody on it has been picked yet.
fn read_reviewers(
    reviews: Vec<WireLatestReview>,
    requests: Vec<WireReviewRequest>,
) -> Vec<Reviewer> {
    let answered = reviews.into_iter().filter_map(|review| {
        let verdict = match review.state.as_str() {
            "APPROVED" => Verdict::Approved,
            "CHANGES_REQUESTED" => Verdict::ChangesRequested,
            "COMMENTED" => Verdict::Commented,
            _ => return None,
        };

        Some(Reviewer {
            name: review.author?.login,
            is_team: false,
            verdict,
        })
    });

    let waiting = requests.into_iter().filter_map(|request| {
        let (name, is_team) = match request.requested_reviewer? {
            WireRequestedReviewer::User { login }
            | WireRequestedReviewer::Bot { login }
            | WireRequestedReviewer::Mannequin { login } => (login, false),
            WireRequestedReviewer::Team { combined_slug } => {
                (combined_slug, true)
            }
            WireRequestedReviewer::Other => return None,
        };

        Some(Reviewer {
            name,
            is_team,
            verdict: Verdict::Waiting,
        })
    });

    let mut reviewers: Vec<Reviewer> = answered.chain(waiting).collect();
    reviewers.sort_by(|left, right| {
        left.verdict
            .cmp(&right.verdict)
            .then(left.name.cmp(&right.name))
    });

    reviewers
}

fn parse_summary(val: &serde_json::Value) -> Result<Summary> {
    let response = WireSummaryResponse::deserialize(val)
        .context("unexpected pull request summary response")?;
    let pr = response
        .data
        .repository
        .and_then(|repository| repository.pull_request)
        .context("PR not found in graphql response")?;

    let threads = Threads {
        unresolved: pr
            .review_threads
            .nodes
            .iter()
            .filter(|thread| !thread.is_resolved)
            .count()
            .try_into()
            .unwrap_or(u32::MAX),
        total: pr.review_threads.total_count,
        is_truncated: pr.review_threads.total_count as usize
            > pr.review_threads.nodes.len(),
    };
    let checks = pr
        .commits
        .nodes
        .into_iter()
        .next()
        .and_then(|node| node.commit.status_check_rollup)
        .map(|rollup| read_checks(rollup.contexts.nodes))
        .unwrap_or_default();

    Ok(Summary {
        author: pr.author.map(|author| author.login).unwrap_or_default(),
        base_ref: pr.base_ref_name,
        head_ref: pr.head_ref_name,
        additions: pr.additions,
        deletions: pr.deletions,
        changed_files: pr.changed_files,
        updated_on: pr.updated_at,
        comments: pr.comments.total_count,
        checks,
        reviewers: read_reviewers(
            pr.latest_reviews
                .map(|reviews| reviews.nodes)
                .unwrap_or_default(),
            pr.review_requests.nodes,
        ),
        threads,
        review_status: review_status(pr.is_draft, pr.review_decision.as_ref()),
        required_approvals: None,
        code_owners: Vec::new(),
    })
}

fn parse_overview(val: &serde_json::Value) -> Result<PullRequestOverview> {
    let summary = parse_summary(val)?;
    let response = WireOverviewResponse::deserialize(val)
        .context("unexpected pull request overview response")?;
    let pr = response
        .data
        .repository
        .and_then(|repository| repository.pull_request)
        .context("PR not found in graphql response")?;

    Ok(PullRequestOverview {
        summary,
        body: pr.body,
        discussion: pr.discussion.nodes.into_iter().map(Into::into).collect(),
        reviews: wire::reviews(pr.reviews.nodes, &[]),
    })
}

fn deserialize_cli_review_decision<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<ReviewDecision>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let decision = Option::<String>::deserialize(deserializer)?;

    match decision.as_deref() {
        None | Some("") => Ok(None),
        Some("APPROVED") => Ok(Some(ReviewDecision::Approved)),
        Some("CHANGES_REQUESTED") => Ok(Some(ReviewDecision::ChangesRequested)),
        Some("REVIEW_REQUIRED") => Ok(Some(ReviewDecision::ReviewRequired)),
        Some(other) => Err(serde::de::Error::unknown_variant(
            other,
            &["APPROVED", "CHANGES_REQUESTED", "REVIEW_REQUIRED"],
        )),
    }
}

const fn review_status(
    is_draft: bool,
    decision: Option<&ReviewDecision>,
) -> ReviewStatus {
    if is_draft {
        return ReviewStatus::Draft;
    }

    match decision {
        Some(ReviewDecision::ChangesRequested) => {
            ReviewStatus::ChangesRequested
        }
        Some(ReviewDecision::ReviewRequired) => ReviewStatus::ReviewRequired,
        Some(ReviewDecision::Approved) => ReviewStatus::Approved,
        None => ReviewStatus::NoDecision,
    }
}

// A request by name outranks one through a team, since it was meant for the
// viewer in particular.
fn review_request(
    requests: Vec<WireReviewRequest>,
    viewer: &Viewer,
) -> ReviewRequest {
    let mut teams = Vec::new();

    for request in requests {
        match request.requested_reviewer {
            Some(WireRequestedReviewer::User { login })
                if login == viewer.login =>
            {
                return ReviewRequest::Viewer;
            }
            Some(WireRequestedReviewer::Team { combined_slug })
                if viewer.teams.contains(&combined_slug) =>
            {
                let slug = combined_slug
                    .split_once('/')
                    .map_or(combined_slug.as_str(), |(_, slug)| slug);
                teams.push(slug.to_owned());
            }
            _ => {}
        }
    }

    if teams.is_empty() {
        return ReviewRequest::Others;
    }

    teams.sort();
    ReviewRequest::Teams(teams)
}

impl WirePullRequest {
    fn into_item(
        self,
        repo: Arc<Repo>,
        viewer: Option<&Viewer>,
    ) -> PullRequestListItem {
        let review_request = viewer
            .zip(self.review_requests)
            .map(|(viewer, requests)| review_request(requests.nodes, viewer));

        PullRequestListItem {
            id: self.id.into(),
            target: prtui_core::PullRequestTarget {
                repo,
                number: self.number,
            },
            title: self.title,
            author: self.author.map(|author| author.login).unwrap_or_default(),
            review_status: if !self.is_draft && self.additions.is_none() {
                ReviewStatus::Loading
            } else {
                review_status(self.is_draft, self.review_decision.as_ref())
            },
            changes: self.additions.zip(self.deletions).map(
                |(additions, deletions)| Changes {
                    additions,
                    deletions,
                },
            ),
            review_request,
        }
    }
}

fn parse_repository_pull_requests(
    repo: Repo,
    viewer: &Viewer,
    bytes: &[u8],
) -> Result<PullRequestList> {
    let mut pulls: Vec<WirePullRequest> = serde_json::from_slice(bytes)
        .context("failed to parse repository pull requests")?;
    pulls.sort_by(|left, right| {
        right
            .updated_at
            .cmp(&left.updated_at)
            .then_with(|| left.number.cmp(&right.number))
    });

    let repo = Arc::new(repo);

    Ok(PullRequestList {
        scope: PullRequestListScope::Repository,
        items: pulls
            .into_iter()
            .map(|pull| pull.into_item(Arc::clone(&repo), Some(viewer)))
            .collect(),
    })
}

fn parse_user_pull_requests(bytes: &[u8]) -> Result<PullRequestList> {
    let pages: Vec<WireUserPullRequestPage> = serde_json::from_slice(bytes)
        .context("failed to parse user pull requests response")?;
    let mut pulls: Vec<_> = pages
        .into_iter()
        .flat_map(|page| page.data.viewer.pull_requests.nodes)
        .collect();
    pulls.sort_by(|left, right| {
        right
            .pull
            .updated_at
            .cmp(&left.pull.updated_at)
            .then_with(|| {
                left.repository
                    .name_with_owner
                    .cmp(&right.repository.name_with_owner)
            })
            .then_with(|| left.pull.number.cmp(&right.pull.number))
    });
    let pulls = pulls
        .into_iter()
        .map(|pull| {
            let repo = Arc::new(parse_repo(&pull.repository.name_with_owner)?);

            Ok(pull.pull.into_item(repo, None))
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(PullRequestList {
        scope: PullRequestListScope::User,
        items: pulls,
    })
}

/// Decodes pages in the same shape as `gh api --paginate --slurp`.
///
/// The byte-oriented entry point keeps `serde_json::Value` inside the GitHub
/// boundary while allowing captured API responses to exercise the real wire
/// decoder.
pub fn parse_files(bytes: &[u8]) -> Result<Vec<ChangedFile>> {
    wire::files(bytes)
}

/// Decodes a captured metadata response through the production wire schema.
pub fn parse_meta(bytes: &[u8]) -> Result<Meta> {
    wire::meta_bytes(bytes)
}

/// Fills in the patches `/files` withheld, from the diff media type.
///
/// `/files` drops `patch` for a file whose own diff is large enough, which
/// leaves the pane blank with nothing to say why. The whole pull request as
/// one diff carries no such per-file cap, so one extra request recovers every
/// patch that arrived missing.
///
/// A pull request too large for even that endpoint keeps the review it came
/// with: those files stay as GitHub sent them rather than failing the load.
async fn fill_withheld_patches(
    repo: &Repo,
    path: &str,
    files: &mut [ChangedFile],
) -> Result<()> {
    if !files.iter().any(ChangedFile::is_patch_withheld) {
        return Ok(());
    }

    let token = token(repo.host.as_deref()).await;
    let url = rest_url(repo, path);

    let diff = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut response = get(&url, DIFF_ACCEPT, token.as_deref())?;
        check(&mut response, "fetching the full diff")?;

        response
            .body_mut()
            .with_config()
            .limit(API_LIMIT)
            .read_to_string()
            .context("failed to read the full diff")
    })
    .await
    .context("full-diff fetch panicked")??;

    let wanted = files
        .iter()
        .filter(|file| file.is_patch_withheld())
        .map(|file| &*file.path)
        .collect();
    let mut patches = wire::split_diff(&diff, &wanted);

    for file in files.iter_mut().filter(|file| file.is_patch_withheld()) {
        if let Some(lines) = patches.remove(&*file.path) {
            file.lines = lines;
        }
    }

    Ok(())
}

/// Changed files with their unified-diff patches. Measured faster than the
/// `Accept: v3.diff` endpoint, and arrives pre-split per file.
async fn fetch_files(repo: &Repo, number: u32) -> Result<Vec<ChangedFile>> {
    let token = token(repo.host.as_deref()).await;
    let first = rest_url(
        repo,
        &format!(
            "/repos/{}/{}/pulls/{number}/files?per_page=100",
            repo.namespace, repo.name
        ),
    );
    let origin: Uri = first.parse().context("invalid GitHub API URL")?;

    let pages = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut files = Vec::with_capacity(100);
        let mut next = Some(first);

        while let Some(url) = next {
            let mut response = get(&url, JSON_ACCEPT, token.as_deref())?;
            check(&mut response, "fetching changed files")?;
            next = next_page(response.headers(), &origin)?;

            let bytes = response
                .body_mut()
                .with_config()
                .limit(API_LIMIT)
                .read_to_vec()
                .context("failed to read /files response")?;

            files.extend(wire::file_page(&bytes)?);
        }

        Ok(files)
    });

    let mut files = pages.await.context("changed-file fetch panicked")??;

    // A pull request too large for the diff endpoint keeps the review it came
    // with: the files it withheld stay empty rather than failing the load.
    let path =
        format!("/repos/{}/{}/pulls/{number}", repo.namespace, repo.name);
    let _ = fill_withheld_patches(repo, &path, &mut files).await;

    Ok(files)
}

async fn fetch_commits(repo: &Repo, number: u32) -> Result<CommitLog> {
    let token = token(repo.host.as_deref()).await;
    let url = graphql_url(repo);
    let variables = serde_json::json!({
        "owner": repo.namespace,
        "repo": repo.name,
        "number": number,
    });

    tokio::task::spawn_blocking(move || {
        let mut value = graphql(
            &url,
            token.as_deref(),
            COMMITS_QUERY,
            &variables,
            "fetching commits",
            Retry::Transient,
        )?;

        let commits =
            &mut value["data"]["repository"]["pullRequest"]["commits"];
        if !commits.is_null() {
            drain(commits, |after| {
                let mut variables = variables.clone();
                variables["after"] = after.into();
                let mut answer = graphql(
                    &url,
                    token.as_deref(),
                    MORE_COMMITS_QUERY,
                    &variables,
                    "fetching commits",
                    Retry::Transient,
                )?;

                Ok(answer["data"]["repository"]["pullRequest"]["commits"]
                    .take())
            })?;
        }

        wire::commit_log(value)
    })
    .await
    .context("commit fetch panicked")?
}

/// Three dots, the way a pull request itself is diffed. The file list rides
/// on the first page alone, so one page of commits is all that is asked for.
async fn fetch_range(
    repo: &Repo,
    base: &str,
    head: &str,
) -> Result<Vec<ChangedFile>> {
    let token = token(repo.host.as_deref()).await;
    let path = format!(
        "/repos/{}/{}/compare/{base}...{head}",
        repo.namespace, repo.name
    );
    let url = rest_url(repo, &format!("{path}?per_page=1"));

    let mut files = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut response = get(&url, JSON_ACCEPT, token.as_deref())?;
        check(&mut response, "comparing commits")?;

        let bytes = response
            .body_mut()
            .with_config()
            .limit(API_LIMIT)
            .read_to_vec()
            .context("failed to read /compare response")?;

        wire::comparison(&bytes)
    })
    .await
    .context("comparison fetch panicked")??;

    let _ = fill_withheld_patches(repo, &path, &mut files).await;

    Ok(files)
}

/// Where a connection continues, or `None` when the page in hand is the last.
fn next_cursor(connection: &serde_json::Value) -> Option<String> {
    let info = connection.get("pageInfo")?;

    if !info.get("hasNextPage")?.as_bool()? {
        return None;
    }

    info.get("endCursor")?.as_str().map(str::to_owned)
}

/// Reads a connection to its end, appending each later page onto the first.
///
/// `fetch` is handed a cursor and answers with the same connection one page
/// further on. The page's own `pageInfo` replaces the one it continues, which
/// is what ends the walk.
fn drain(
    connection: &mut serde_json::Value,
    mut fetch: impl FnMut(&str) -> Result<serde_json::Value>,
) -> Result<()> {
    while let Some(cursor) = next_cursor(connection) {
        let mut page = fetch(&cursor)?;

        let serde_json::Value::Array(nodes) = page["nodes"].take() else {
            bail!("a later page arrived with no nodes");
        };

        let Some(held) = connection["nodes"].as_array_mut() else {
            bail!("a connection arrived with no nodes");
        };

        held.extend(nodes);
        connection["pageInfo"] = page["pageInfo"].take();
    }

    Ok(())
}

fn drain_threads(
    connection: &mut serde_json::Value,
    mut ids_after: impl FnMut(&str) -> Result<serde_json::Value>,
    threads: impl Fn(&[String]) -> Result<serde_json::Value> + Sync,
    mut on_page: impl FnMut(&serde_json::Value),
) -> Result<()> {
    let Some(mut cursor) = next_cursor(connection) else {
        return Ok(());
    };

    std::thread::scope(|scope| -> Result<()> {
        let mut tasks = std::collections::VecDeque::new();

        loop {
            let mut page = ids_after(&cursor)?;
            let ids = page["nodes"]
                .as_array()
                .context("a later page arrived with no nodes")?
                .iter()
                .map(|node| {
                    node["id"]
                        .as_str()
                        .map(str::to_owned)
                        .context("a thread arrived with no id")
                })
                .collect::<Result<Vec<_>>>()?;

            if tasks.len() == THREAD_CONCURRENCY
                && let Some(task) = tasks.pop_front()
            {
                append_threads(connection, join_threads(task)?)?;
                on_page(connection);
            }
            let threads = &threads;
            tasks.push_back(scope.spawn(move || threads(&ids)));

            let Some(next) = next_cursor(&page) else {
                connection["pageInfo"] = page["pageInfo"].take();
                break;
            };
            cursor = next;
        }

        for task in tasks {
            append_threads(connection, join_threads(task)?)?;
            on_page(connection);
        }
        Ok(())
    })
}

fn append_threads(
    connection: &mut serde_json::Value,
    page: serde_json::Value,
) -> Result<()> {
    let serde_json::Value::Array(nodes) = page else {
        bail!("a page of threads arrived with no nodes");
    };
    let held = connection["nodes"]
        .as_array_mut()
        .context("a connection arrived with no nodes")?;

    // A thread deleted since its id was listed comes back as null.
    held.extend(nodes.into_iter().filter(|node| !node.is_null()));
    Ok(())
}

fn join_threads(
    task: std::thread::ScopedJoinHandle<'_, Result<serde_json::Value>>,
) -> Result<serde_json::Value> {
    task.join()
        .map_err(|_| anyhow::anyhow!("review thread fetch panicked"))?
}

/// Fills in every connection [`THREADS_QUERY`] cut short.
///
/// GitHub caps a connection at 100 nodes, so a review with more files,
/// conversations or comments than that arrives truncated and silently
/// disagrees with what the browser shows. Only the overflow costs a round
/// trip: a review that fits in one page leaves here untouched.
fn complete_meta(
    url: &str,
    token: Option<&str>,
    variables: &serde_json::Value,
    value: &mut serde_json::Value,
    mut progress: impl FnMut(&serde_json::Value),
) -> Result<()> {
    let pr = &mut value["data"]["repository"]["pullRequest"];
    if pr.is_null() {
        return Ok(());
    }

    let page = |query: &'static str, what: &'static str, after: &str| {
        let mut variables = variables.clone();
        variables["after"] = after.into();

        graphql(url, token, query, &variables, what, Retry::Transient)
    };

    for (field, query, what) in [
        ("files", MORE_FILES_QUERY, "fetching the changed file list"),
        (
            "discussion",
            MORE_DISCUSSION_QUERY,
            "fetching pull request comments",
        ),
        ("timeline", MORE_TIMELINE_QUERY, "fetching the timeline"),
    ] {
        drain(&mut pr[field], |after| {
            let mut answer = page(query, what, after)?;

            Ok(answer["data"]["repository"]["pullRequest"][field].take())
        })?;
    }

    let mut threads = pr["reviewThreads"].take();
    if let Some(nodes) = threads["nodes"].as_array_mut() {
        complete_comments(url, token, nodes)?;
    }

    // Only whole threads are handed over, so a snapshot never shows a
    // conversation cut short.
    let mut snapshot = |threads: &serde_json::Value| {
        let mut value = value.clone();
        value["data"]["repository"]["pullRequest"]["reviewThreads"] =
            threads.clone();
        progress(&value);
    };
    if next_cursor(&threads).is_some() {
        snapshot(&threads);
    }

    let what = "fetching review threads";
    drain_threads(
        &mut threads,
        |after| {
            let mut answer = page(MORE_THREAD_IDS_QUERY, what, after)?;

            Ok(answer["data"]["repository"]["pullRequest"]["reviewThreads"]
                .take())
        },
        |ids| {
            let variables = serde_json::json!({ "ids": ids });
            let mut answer = graphql(
                url,
                token,
                THREADS_BY_ID_QUERY,
                &variables,
                what,
                Retry::Transient,
            )?;

            let mut nodes = answer["data"]["nodes"].take();
            if let Some(nodes) = nodes.as_array_mut() {
                complete_comments(url, token, nodes)?;
            }
            Ok(nodes)
        },
        &mut snapshot,
    )?;

    value["data"]["repository"]["pullRequest"]["reviewThreads"] = threads;
    Ok(())
}

fn complete_comments(
    url: &str,
    token: Option<&str>,
    threads: &mut [serde_json::Value],
) -> Result<()> {
    for thread in threads {
        let Some(id) = thread["id"].as_str().map(str::to_owned) else {
            continue;
        };

        drain(&mut thread["comments"], |after| {
            let variables = serde_json::json!({ "id": &id, "after": after });
            let mut answer = graphql(
                url,
                token,
                MORE_THREAD_COMMENTS_QUERY,
                &variables,
                "fetching a conversation",
                Retry::Transient,
            )?;

            Ok(answer["data"]["node"]["comments"].take())
        })?;
    }

    Ok(())
}

fn complete_overview(
    url: &str,
    token: Option<&str>,
    variables: &serde_json::Value,
    value: &mut serde_json::Value,
) -> Result<()> {
    let pr = &mut value["data"]["repository"]["pullRequest"];
    if pr.is_null() {
        return Ok(());
    }
    let discussion = &mut pr["discussion"];

    drain(discussion, |after| {
        let variables = serde_json::json!({
            "owner": variables["owner"],
            "repo": variables["repo"],
            "number": variables["number"],
            "after": after,
        });
        let mut answer = graphql(
            url,
            token,
            MORE_DISCUSSION_QUERY,
            &variables,
            "fetching pull request comments",
            Retry::Transient,
        )?;

        Ok(answer["data"]["repository"]["pullRequest"]["discussion"].take())
    })
}

/// PR metadata plus review threads, in one round trip plus whatever the caps
/// on its connections left behind.
async fn fetch_meta(
    repo: &Repo,
    number: u32,
    mut progress: impl FnMut(Meta) + Send + 'static,
) -> Result<Meta> {
    let token = token(repo.host.as_deref()).await;
    let url = graphql_url(repo);
    let variables = serde_json::json!({
        "owner": repo.namespace,
        "repo": repo.name,
        "number": number,
    });

    tokio::task::spawn_blocking(move || {
        let mut value = graphql(
            &url,
            token.as_deref(),
            THREADS_QUERY,
            &variables,
            "fetching pull request metadata",
            Retry::Transient,
        )?;

        complete_meta(
            &url,
            token.as_deref(),
            &variables,
            &mut value,
            |snapshot| {
                if let Ok(meta) = wire::meta(snapshot.clone()) {
                    progress(meta);
                }
            },
        )?;

        wire::meta(value)
    })
    .await
    .context("metadata fetch panicked")?
}

/// One file at one commit, which is what fills a gap the patch left out.
///
/// The contents endpoint serves the blob directly under the raw media type, so
/// nothing has to be pulled back out of a JSON envelope on the way in.
async fn fetch_blob(repo: &Repo, path: &str, commit: &str) -> Result<String> {
    let token = token(repo.host.as_deref()).await;
    let url = rest_url(
        repo,
        &format!(
            "/repos/{}/{}/contents/{}?ref={commit}",
            repo.namespace,
            repo.name,
            escape_path(path)
        ),
    );

    tokio::task::spawn_blocking(move || {
        let mut response = get(&url, RAW_ACCEPT, token.as_deref())?;
        check(&mut response, "fetching file contents")?;

        response
            .body_mut()
            .with_config()
            .limit(BLOB_LIMIT)
            .read_to_string()
            .context("failed to read file contents")
    })
    .await
    .context("file fetch panicked")?
}

/// A mutation that is not safe to send twice. A timeout or a 502 says the
/// answer went missing, never that the write did not land, so only a refusal
/// is retried.
async fn mutate(
    repo: &Repo,
    query: &'static str,
    variables: serde_json::Value,
    what: &'static str,
) -> Result<serde_json::Value> {
    let token = write_token(repo).await?;
    let url = graphql_url(repo);

    tokio::task::spawn_blocking(move || {
        graphql(
            &url,
            Some(token.as_ref()),
            query,
            &variables,
            what,
            Retry::Refusals,
        )
    })
    .await
    .context("mutation panicked")?
}

/// Files one draft comment against the pending review, opening that review when
/// its typed target is the pull request. The wire response is decoded before
/// it crosses back into the runtime.
async fn add_thread(repo: &Repo, thread: NewThread) -> Result<AddedThread> {
    let value = mutate(
        repo,
        ADD_THREAD_MUTATION,
        wire::thread_variables(thread),
        "saving draft",
    )
    .await?;

    wire::added_thread(value)
}

async fn update_comment(
    repo: &Repo,
    comment: Arc<str>,
    body: String,
) -> Result<()> {
    mutate(
        repo,
        UPDATE_COMMENT_MUTATION,
        serde_json::json!({ "id": &*comment, "body": body }),
        "updating draft",
    )
    .await
    .map(|_| ())
}

async fn delete_comment(repo: &Repo, comment: Arc<str>) -> Result<()> {
    mutate(
        repo,
        DELETE_COMMENT_MUTATION,
        serde_json::json!({ "id": &*comment }),
        "discarding draft",
    )
    .await
    .map(|_| ())
}

/// Publishes an existing pending review or creates a verdict-only review when
/// no draft opened one. The target determines the mutation and wire field.
async fn submit_review(
    repo: &Repo,
    parent: Parent,
    event: ReviewEvent,
    body: String,
) -> Result<()> {
    let query = match parent {
        Parent::Review(_) => SUBMIT_REVIEW_MUTATION,
        Parent::PullRequest(_) => CREATE_REVIEW_MUTATION,
    };
    let variables = wire::review_variables(parent, event, body);

    mutate(repo, query, variables, "submitting review")
        .await
        .map(|_| ())
}

/// A reply is a standalone comment addressed to the thread's first comment; it
/// posts immediately rather than waiting for a review to be submitted.
async fn reply(
    repo: &Repo,
    number: u32,
    in_reply_to: Arc<str>,
    body: String,
) -> Result<()> {
    let in_reply_to = in_reply_to
        .parse::<u64>()
        .context("GitHub returned an invalid reply target")?;
    let token = write_token(repo).await?;
    let url = rest_url(
        repo,
        &format!(
            "/repos/{}/{}/pulls/{number}/comments",
            repo.namespace, repo.name
        ),
    );
    let payload =
        serde_json::json!({ "body": body, "in_reply_to": in_reply_to });

    tokio::task::spawn_blocking(move || {
        let mut response =
            post(&url, Some(token.as_ref()), &payload, Retry::Refusals)?;
        check(&mut response, "posting reply")
    })
    .await
    .context("reply panicked")?
}

async fn add_comment(repo: &Repo, number: u32, body: String) -> Result<()> {
    let token = write_token(repo).await?;
    let url = rest_url(
        repo,
        &format!(
            "/repos/{}/{}/issues/{number}/comments",
            repo.namespace, repo.name
        ),
    );
    let payload = serde_json::json!({ "body": body });

    tokio::task::spawn_blocking(move || {
        let mut response =
            post(&url, Some(token.as_ref()), &payload, Retry::Refusals)?;
        check(&mut response, "posting comment")
    })
    .await
    .context("comment panicked")?
}

async fn set_resolved(
    repo: &Repo,
    thread_id: Arc<str>,
    is_resolved: bool,
) -> Result<()> {
    let (query, what) = if is_resolved {
        (RESOLVE_MUTATION, "resolving thread")
    } else {
        (UNRESOLVE_MUTATION, "unresolving thread")
    };

    mutate(repo, query, serde_json::json!({ "id": &*thread_id }), what)
        .await
        .map(|_| ())
}

/// A file's read-through mark, which GitHub keys on the pull request node
/// rather than on the changed file: a path is all it takes to name one.
async fn set_viewed(
    repo: &Repo,
    pr: Arc<str>,
    path: &str,
    is_viewed: bool,
) -> Result<()> {
    let (query, what) = if is_viewed {
        (MARK_VIEWED_MUTATION, "marking the file viewed")
    } else {
        (UNMARK_VIEWED_MUTATION, "marking the file unviewed")
    };

    mutate(
        repo,
        query,
        serde_json::json!({ "id": &*pr, "path": path }),
        what,
    )
    .await
    .map(|_| ())
}

/// Statuspage ranks a component from `operational` up to `major_outage`.
fn severity(status: &str) -> u8 {
    match status {
        "major_outage" => 3,
        "partial_outage" => 2,
        "degraded_performance" => 1,
        _ => 0,
    }
}

/// The worst state among the components a review needs. Which ones they are
/// does not change what the reader can do about it, so the line just names the
/// incident and gets out of the way.
fn summarize_outage(val: &serde_json::Value) -> Option<String> {
    let worst = val
        .get("components")?
        .as_array()?
        .iter()
        .filter_map(|component| {
            let name = component.get("name")?.as_str()?;
            let status = component.get("status")?.as_str()?;
            STATUS_COMPONENTS.contains(&name).then_some(status)
        })
        .filter(|status| severity(status) > 0)
        .max_by_key(|status| severity(status))?;

    Some(format!("github {}", worst.replace('_', " ")))
}

/// GitHub's incident feed.
///
/// Statuspage runs on its own infrastructure, so it stays up through the
/// outages it reports. Only consulted once a request has already failed, which
/// keeps the healthy path free of it.
async fn fetch_outage(repo: &Repo) -> Option<String> {
    // githubstatus.com describes github.com. An enterprise host being down is
    // not something it has ever heard of.
    if enterprise_host(repo).is_some() {
        return None;
    }

    tokio::task::spawn_blocking(|| {
        let mut response = get(STATUS_URL, JSON_ACCEPT, None).ok()?;
        check(&mut response, "reading GitHub status").ok()?;

        let val: serde_json::Value = response
            .body_mut()
            .with_config()
            .limit(API_LIMIT)
            .read_json()
            .ok()?;

        summarize_outage(&val)
    })
    .await
    .ok()?
}

const LISTING_BATCH_SIZE: usize = 20;
const LISTING_CONCURRENCY: usize = 4;

fn complete_listing(
    url: &str,
    token: &str,
    nodes: &mut serde_json::Value,
) -> Result<()> {
    let nodes = nodes.as_array_mut().context("missing pull request rows")?;
    let query = format!(
        "query($ids:[ID!]!) {{ nodes(ids:$ids) {{ ... on PullRequest {{ id ...ListingDetails }} }} }}\n{LISTING_DETAILS_FRAGMENT}"
    );

    for group in nodes.chunks_mut(LISTING_BATCH_SIZE * LISTING_CONCURRENCY) {
        std::thread::scope(|scope| -> Result<()> {
            let tasks: Vec<_> = group
                .chunks_mut(LISTING_BATCH_SIZE)
                .map(|batch| {
                    let query = &query;
                    scope.spawn(move || -> Result<()> {
                        let ids: Vec<_> = batch
                            .iter()
                            .map(|row| {
                                row["id"]
                                    .as_str()
                                    .context("missing pull request ID")
                            })
                            .collect::<Result<_>>()?;
                        let details = graphql(
                            url,
                            Some(token),
                            query,
                            &serde_json::json!({"ids": ids}),
                            "fetching pull request list details",
                            Retry::Transient,
                        )?;
                        merge_listing_details(batch, &details["data"]["nodes"])
                    })
                })
                .collect();
            for task in tasks {
                task.join().map_err(|_| {
                    anyhow::anyhow!("listing details task panicked")
                })??;
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn merge_listing_details(
    rows: &mut [serde_json::Value],
    details: &serde_json::Value,
) -> Result<()> {
    let details = details.as_array().context("missing listing details")?;
    for row in rows {
        let id = row["id"].as_str().context("missing pull request ID")?;
        let detail = details
            .iter()
            .find(|detail| detail["id"].as_str() == Some(id))
            .context("pull request details unavailable")?;
        for field in ["reviewDecision", "additions", "deletions"] {
            row[field] = detail
                .get(field)
                .with_context(|| format!("missing listing detail: {field}"))?
                .clone();
        }
    }
    Ok(())
}

async fn fetch_listing_details(
    mut items: Vec<PullRequestListItem>,
) -> Result<Vec<PullRequestListItem>> {
    let Some(first) = items.first() else {
        return Ok(items);
    };
    let token = write_token(&first.target.repo).await?;
    let url = graphql_url(&first.target.repo);
    if items
        .iter()
        .any(|item| graphql_url(&item.target.repo) != url)
    {
        bail!("listing detail batch crosses GitHub hosts");
    }
    let mut rows = serde_json::Value::Array(
        items
            .iter()
            .map(|item| serde_json::json!({"id": item.id.as_ref()}))
            .collect(),
    );
    tokio::task::spawn_blocking(move || {
        complete_listing(&url, &token, &mut rows)?;
        for (item, row) in items.iter_mut().zip(rows.as_array().unwrap()) {
            let decision =
                deserialize_cli_review_decision(&row["reviewDecision"])?;
            item.review_status = review_status(
                matches!(item.review_status, ReviewStatus::Draft),
                decision.as_ref(),
            );
            item.changes = Some(Changes {
                additions: serde_json::from_value(row["additions"].clone())?,
                deletions: serde_json::from_value(row["deletions"].clone())?,
            });
        }
        Ok(items)
    })
    .await
    .context("listing detail fetch panicked")?
}

// Reading teams needs the `read:org` scope; without it team requests read as
// someone else's rather than failing the listing.
fn viewer_teams(repo: &Repo, token: &str) -> HashSet<String> {
    let first = rest_url(repo, "/user/teams?per_page=100");
    let Ok(origin) = first.parse::<Uri>() else {
        return HashSet::new();
    };
    let mut teams = HashSet::new();
    let mut next = Some(first);

    while let Some(url) = next {
        let page = (|| -> Result<_> {
            let mut response = get(&url, JSON_ACCEPT, Some(token))?;
            check(&mut response, "listing viewer teams")?;
            let next = next_page(response.headers(), &origin)?;
            let page: Vec<WireTeam> = response
                .body_mut()
                .with_config()
                .limit(API_LIMIT)
                .read_json()
                .context("failed to parse viewer teams")?;

            Ok((page, next))
        })();
        let Ok((page, cursor)) = page else {
            return HashSet::new();
        };

        teams.extend(
            page.into_iter().map(|team| {
                format!("{}/{}", team.organization.login, team.slug)
            }),
        );
        next = cursor;
    }

    teams
}

async fn repository_pull_requests(
    repo: Repo,
    include_details: bool,
) -> Result<PullRequestList> {
    let token = write_token(&repo).await?;
    let url = graphql_url(&repo);
    let variables = serde_json::json!({
        "owner": repo.namespace,
        "repo": repo.name,
    });

    let teams = tokio::task::spawn_blocking({
        let repo = repo.clone();
        let token = Arc::clone(&token);
        move || viewer_teams(&repo, &token)
    });
    let listing = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut value = graphql(
            &url,
            Some(&token),
            &format!(
                "{REPOSITORY_PULL_REQUESTS_QUERY}\n{LISTING_ROW_FRAGMENT}"
            ),
            &variables,
            "listing repository pull requests",
            Retry::Transient,
        )?;
        let nodes = &mut value["data"]["repository"]["pullRequests"]["nodes"];
        if include_details {
            complete_listing(&url, &token, nodes)?;
        }
        let login = value["data"]["viewer"]["login"]
            .as_str()
            .context("missing viewer login")?
            .to_owned();
        let nodes = serde_json::to_vec(
            &value["data"]["repository"]["pullRequests"]["nodes"],
        )?;

        Ok((repo, login, nodes))
    });

    let (repo, login, nodes) =
        listing.await.context("repository listing panicked")??;
    let viewer = Viewer {
        login,
        teams: teams.await.context("viewer team lookup panicked")?,
    };

    parse_repository_pull_requests(repo, &viewer, &nodes)
}

/// The summary panel's one round trip, asked for only when the panel is
/// opened on a pull request it has not read yet.
async fn fetch_summary(repo: &Repo, number: u32) -> Result<Summary> {
    let token = token(repo.host.as_deref()).await;
    let url = graphql_url(repo);
    let variables = serde_json::json!({
        "owner": repo.namespace,
        "repo": repo.name,
        "number": number,
        "includeProse": false,
    });

    let repo = repo.clone();
    tokio::task::spawn_blocking(move || {
        let mut val = graphql(
            &url,
            token.as_deref(),
            SUMMARY_QUERY,
            &variables,
            "fetching the pull request summary",
            Retry::Transient,
        )?;

        let mut summary = parse_summary(&val)?;
        let token = token.as_deref();
        summary.required_approvals =
            required_approvals(&repo, &summary.base_ref, token)?;

        let Some(file) = read_codeowners(&repo, &summary.base_ref, token)?
        else {
            return Ok(summary);
        };
        let files = &mut val["data"]["repository"]["pullRequest"]["files"];
        drain(files, |after| {
            let variables = serde_json::json!({
                "owner": variables["owner"],
                "repo": variables["repo"],
                "number": variables["number"],
                "after": after,
            });
            let mut answer = graphql(
                &url,
                token,
                MORE_FILES_QUERY,
                &variables,
                "fetching the changed files",
                Retry::Transient,
            )?;

            Ok(answer["data"]["repository"]["pullRequest"]["files"].take())
        })?;

        let paths = files["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|file| file["path"].as_str());
        summary.code_owners = codeowners::owners(&file, paths);
        Ok(summary)
    })
    .await
    .context("summary fetch panicked")?
}

// The most approvals any ruleset on the branch asks for. Rulesets are open to
// anyone who can read the repository, unlike classic branch protection, so
// a branch guarded only that way reads as unknown.
fn required_approvals(
    repo: &Repo,
    branch: &str,
    token: Option<&str>,
) -> Result<Option<u32>> {
    let url = rest_url(
        repo,
        &format!(
            "/repos/{}/{}/rules/branches/{}",
            repo.namespace,
            repo.name,
            escape_path(branch)
        ),
    );
    let mut response = get(&url, JSON_ACCEPT, token)?;
    if matches!(response.status().as_u16(), 403 | 404) {
        return Ok(None);
    }
    check(&mut response, "reading the branch rules")?;

    let rules: Vec<WireBranchRule> = response
        .body_mut()
        .read_json()
        .context("unexpected branch rules response")?;

    Ok(rules
        .into_iter()
        .filter(|rule| rule.kind == "pull_request")
        .filter_map(|rule| rule.parameters?.required_approving_review_count)
        .max()
        .filter(|&count| count > 0))
}

fn read_codeowners(
    repo: &Repo,
    branch: &str,
    token: Option<&str>,
) -> Result<Option<String>> {
    for location in codeowners::LOCATIONS {
        let url = rest_url(
            repo,
            &format!(
                "/repos/{}/{}/contents/{location}?ref={}",
                repo.namespace,
                repo.name,
                escape_path(branch)
            ),
        );
        let mut response = get(&url, RAW_ACCEPT, token)?;
        if response.status().as_u16() == 404 {
            continue;
        }
        check(&mut response, "reading CODEOWNERS")?;

        let file = response
            .body_mut()
            .with_config()
            .limit(BLOB_LIMIT)
            .read_to_string()
            .context("failed to read CODEOWNERS")?;
        return Ok(Some(file));
    }

    Ok(None)
}

async fn fetch_overview(
    repo: &Repo,
    number: u32,
) -> Result<PullRequestOverview> {
    let token = token(repo.host.as_deref()).await;
    let url = graphql_url(repo);
    let variables = serde_json::json!({
        "owner": repo.namespace,
        "repo": repo.name,
        "number": number,
        "includeProse": true,
    });

    tokio::task::spawn_blocking(move || {
        let mut value = graphql(
            &url,
            token.as_deref(),
            SUMMARY_QUERY,
            &variables,
            "fetching the pull request overview",
            Retry::Transient,
        )?;
        complete_overview(&url, token.as_deref(), &variables, &mut value)?;

        parse_overview(&value)
    })
    .await
    .context("overview fetch panicked")?
}

async fn user_pull_requests(include_details: bool) -> Result<PullRequestList> {
    let host = std::env::var("GH_HOST")
        .ok()
        .filter(|host| !host.is_empty());
    let repo = Repo {
        host,
        namespace: String::new(),
        name: String::new(),
    };
    let token = write_token(&repo).await?;
    let url = graphql_url(&repo);

    tokio::task::spawn_blocking(move || {
        let mut value = graphql(
            &url,
            Some(&token),
            &format!("{USER_PULL_REQUESTS_QUERY}\n{LISTING_ROW_FRAGMENT}"),
            &serde_json::json!({}),
            "listing user pull requests",
            Retry::Transient,
        )?;
        drain(&mut value["data"]["viewer"]["pullRequests"], |cursor| {
            let mut page = graphql(
                &url,
                Some(&token),
                &format!("{USER_PULL_REQUESTS_QUERY}\n{LISTING_ROW_FRAGMENT}"),
                &serde_json::json!({"endCursor": cursor}),
                "listing more user pull requests",
                Retry::Transient,
            )?;

            Ok(page["data"]["viewer"]["pullRequests"].take())
        })?;
        if include_details {
            complete_listing(
                &url,
                &token,
                &mut value["data"]["viewer"]["pullRequests"]["nodes"],
            )?;
        }
        let mut list =
            parse_user_pull_requests(&serde_json::to_vec(&[value])?)?;
        for item in &mut list.items {
            Arc::make_mut(&mut item.target.repo)
                .host
                .clone_from(&repo.host);
        }

        Ok(list)
    })
    .await
    .context("user listing panicked")?
}

impl Provider for GitHub {
    fn parse_repo(self, slug: &str) -> Result<Repo> {
        parse_repo(slug)
    }

    fn pull_request_url(self, repo: &Repo, number: u32) -> String {
        format!("{}/pull/{number}", web_url(repo))
    }

    fn comment_url(
        self,
        repo: &Repo,
        number: u32,
        reply_target: &str,
    ) -> String {
        format!(
            "{}#discussion_r{reply_target}",
            self.pull_request_url(repo, number)
        )
    }

    fn discussion_url(
        self,
        repo: &Repo,
        number: u32,
        reply_target: &str,
    ) -> String {
        format!(
            "{}#issuecomment-{reply_target}",
            self.pull_request_url(repo, number)
        )
    }

    fn review_url(self, repo: &Repo, number: u32, link_target: &str) -> String {
        format!(
            "{}#pullrequestreview-{link_target}",
            self.pull_request_url(repo, number)
        )
    }

    fn blob_url(
        self,
        repo: &Repo,
        commit: &str,
        path: &str,
        lines: Option<(u32, u32)>,
    ) -> String {
        let base =
            format!("{}/blob/{commit}/{}", web_url(repo), escape_path(path));

        match lines {
            None => base,
            Some((start, end)) if start == end => format!("{base}#L{start}"),
            Some((start, end)) => format!("{base}#L{start}-L{end}"),
        }
    }

    async fn repository_pull_requests(
        self,
        repo: Repo,
        include_details: bool,
    ) -> Result<PullRequestList> {
        repository_pull_requests(repo, include_details).await
    }

    async fn user_pull_requests(
        self,
        include_details: bool,
    ) -> Result<PullRequestList> {
        user_pull_requests(include_details).await
    }

    async fn fetch_listing_details(
        self,
        items: Vec<PullRequestListItem>,
    ) -> Result<Vec<PullRequestListItem>> {
        fetch_listing_details(items).await
    }

    async fn fetch_summary(self, repo: &Repo, number: u32) -> Result<Summary> {
        fetch_summary(repo, number).await
    }

    async fn fetch_overview(
        self,
        repo: &Repo,
        number: u32,
    ) -> Result<PullRequestOverview> {
        fetch_overview(repo, number).await
    }

    async fn fetch_files(
        self,
        repo: &Repo,
        number: u32,
    ) -> Result<Vec<ChangedFile>> {
        fetch_files(repo, number).await
    }

    async fn fetch_commits(
        self,
        repo: &Repo,
        number: u32,
    ) -> Result<CommitLog> {
        fetch_commits(repo, number).await
    }

    async fn fetch_range(
        self,
        repo: &Repo,
        base: &str,
        head: &str,
    ) -> Result<Vec<ChangedFile>> {
        fetch_range(repo, base, head).await
    }

    async fn fetch_meta(
        self,
        repo: &Repo,
        number: u32,
        progress: impl FnMut(Meta) + Send + 'static,
    ) -> Result<Meta> {
        fetch_meta(repo, number, progress).await
    }

    async fn fetch_blob(
        self,
        repo: &Repo,
        path: &str,
        commit: &str,
    ) -> Result<String> {
        fetch_blob(repo, path, commit).await
    }

    async fn add_thread(
        self,
        repo: &Repo,
        thread: NewThread,
    ) -> Result<AddedThread> {
        add_thread(repo, thread).await
    }

    async fn update_comment(
        self,
        repo: &Repo,
        comment: Arc<str>,
        body: String,
    ) -> Result<()> {
        update_comment(repo, comment, body).await
    }

    async fn delete_comment(
        self,
        repo: &Repo,
        comment: Arc<str>,
    ) -> Result<()> {
        delete_comment(repo, comment).await
    }

    async fn submit_review(
        self,
        repo: &Repo,
        parent: Parent,
        event: ReviewEvent,
        body: String,
    ) -> Result<()> {
        submit_review(repo, parent, event, body).await
    }

    async fn add_comment(
        self,
        repo: &Repo,
        number: u32,
        body: String,
    ) -> Result<()> {
        add_comment(repo, number, body).await
    }

    async fn reply(
        self,
        repo: &Repo,
        number: u32,
        in_reply_to: Arc<str>,
        body: String,
    ) -> Result<()> {
        reply(repo, number, in_reply_to, body).await
    }

    async fn set_resolved(
        self,
        repo: &Repo,
        thread_id: Arc<str>,
        is_resolved: bool,
    ) -> Result<()> {
        set_resolved(repo, thread_id, is_resolved).await
    }

    async fn set_viewed(
        self,
        repo: &Repo,
        pr: Arc<str>,
        path: &str,
        is_viewed: bool,
    ) -> Result<()> {
        set_viewed(repo, pr, path, is_viewed).await
    }

    async fn fetch_outage(self, repo: &Repo) -> Option<String> {
        fetch_outage(repo).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_is_usable_through_the_provider_boundary() {
        let provider = GitHub;
        let repo = provider.parse_repo("owner/repo").unwrap();

        assert_eq!(repo.slug(), "owner/repo");
        assert_eq!(
            provider.pull_request_url(&repo, 42),
            "https://github.com/owner/repo/pull/42"
        );
        assert_eq!(
            provider.blob_url(&repo, "abc123", "src/a b.rs", Some((7, 9))),
            "https://github.com/owner/repo/blob/abc123/src/a%20b.rs#L7-L9"
        );
    }

    #[test]
    fn reports_only_the_components_a_review_depends_on() {
        let feed = |components: serde_json::Value| serde_json::json!({ "components": components });

        // The real 2026-08-17 shape: plenty broken, two of it ours.
        let outage = feed(serde_json::json!([
            { "name": "Git Operations", "status": "degraded_performance" },
            { "name": "API Requests", "status": "major_outage" },
            { "name": "Pull Requests", "status": "major_outage" },
            { "name": "Actions", "status": "major_outage" },
            { "name": "Packages", "status": "operational" },
        ]));
        assert_eq!(
            summarize_outage(&outage).as_deref(),
            Some("github major outage")
        );

        // The worst of the two leads, so a partial outage is not hidden
        // behind a component that is merely slow.
        let mixed = feed(serde_json::json!([
            { "name": "API Requests", "status": "degraded_performance" },
            { "name": "Pull Requests", "status": "partial_outage" },
        ]));
        assert_eq!(
            summarize_outage(&mixed).as_deref(),
            Some("github partial outage")
        );

        // Everything we ride on is up, so the failure was this request's own
        // and claiming an incident would send the reader the wrong way.
        let elsewhere = feed(serde_json::json!([
            { "name": "API Requests", "status": "operational" },
            { "name": "Actions", "status": "major_outage" },
        ]));
        assert_eq!(summarize_outage(&elsewhere), None);
        assert_eq!(summarize_outage(&serde_json::json!({})), None);
    }

    /// A connection as GitHub sends it: the nodes in hand, and whether more
    /// of them are waiting behind a cursor.
    fn connection(nodes: &[u32], after: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "pageInfo": {
                "hasNextPage": after.is_some(),
                "endCursor": after,
            },
            "nodes": nodes,
        })
    }

    fn node_values(connection: &serde_json::Value) -> Vec<u32> {
        connection["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|node| node.as_u64().unwrap() as u32)
            .collect()
    }

    /// The common case, and the one that has to stay free: a review that fits
    /// inside one page asks GitHub for nothing more.
    #[test]
    fn a_connection_that_fits_in_one_page_costs_no_round_trip() {
        let mut held = connection(&[1, 2, 3], None);

        drain(&mut held, |_| panic!("fetched a page that was not needed"))
            .unwrap();

        assert_eq!(node_values(&held), [1, 2, 3]);
    }

    /// Every page after the first is appended in the order it arrives, and the
    /// cursor each one carries is what says whether to keep going.
    #[test]
    fn a_capped_connection_is_read_to_its_end() {
        let mut held = connection(&[1, 2], Some("one"));
        let mut asked = Vec::new();

        drain(&mut held, |cursor| {
            asked.push(cursor.to_owned());

            Ok(match cursor {
                "one" => connection(&[3, 4], Some("two")),
                _ => connection(&[5], None),
            })
        })
        .unwrap();

        assert_eq!(asked, ["one", "two"]);
        assert_eq!(node_values(&held), [1, 2, 3, 4, 5]);
        assert_eq!(next_cursor(&held), None);
    }

    /// A page that came back the wrong shape has to say so. Dropping it would
    /// silently truncate the review, which is the defect being fixed.
    #[test]
    fn a_page_that_arrives_malformed_fails_rather_than_truncating() {
        let mut held = connection(&[1], Some("one"));

        let error = drain(&mut held, |_| Ok(serde_json::json!({})))
            .unwrap_err()
            .to_string();

        assert!(error.contains("no nodes"), "{error}");
    }

    fn thread_ids(connection: &serde_json::Value) -> Vec<String> {
        connection["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|node| node["id"].as_str().unwrap().to_owned())
            .collect()
    }

    fn id_page(ids: &[&str], after: Option<&str>) -> serde_json::Value {
        let nodes: Vec<_> = ids
            .iter()
            .map(|id| serde_json::json!({ "id": id }))
            .collect();
        serde_json::json!({
            "pageInfo": { "hasNextPage": after.is_some(), "endCursor": after },
            "nodes": nodes,
        })
    }

    #[test]
    fn threads_past_the_first_page_are_read_by_id_in_order() {
        let mut held = id_page(&["a"], Some("one"));
        let pages = std::sync::Mutex::new(Vec::new());
        let mut seen = Vec::new();

        drain_threads(
            &mut held,
            |cursor| {
                Ok(match cursor {
                    "one" => id_page(&["b", "gone"], Some("two")),
                    _ => id_page(&["c"], None),
                })
            },
            |ids| {
                pages.lock().unwrap().push(ids.to_vec());
                let nodes: Vec<_> = ids
                    .iter()
                    .map(|id| match id.as_str() {
                        "gone" => serde_json::Value::Null,
                        id => serde_json::json!({ "id": id }),
                    })
                    .collect();
                Ok(nodes.into())
            },
            |connection| seen.push(thread_ids(connection)),
        )
        .unwrap();

        assert_eq!(seen, [vec!["a", "b"], vec!["a", "b", "c"]]);
        assert_eq!(thread_ids(&held), ["a", "b", "c"]);
        assert_eq!(next_cursor(&held), None);
        let mut pages = pages.into_inner().unwrap();
        pages.sort();
        assert_eq!(pages, [vec!["b", "gone"], vec!["c"]]);
    }

    #[test]
    fn threads_that_fit_in_one_page_cost_no_round_trip() {
        let mut held = id_page(&["a"], None);

        drain_threads(
            &mut held,
            |_| panic!("listed ids that were not needed"),
            |_| panic!("fetched threads that were not needed"),
            |_| panic!("reported a page that was not read"),
        )
        .unwrap();

        assert_eq!(thread_ids(&held), ["a"]);
    }

    #[test]
    fn a_failed_page_of_threads_fails_the_fetch() {
        let mut held = id_page(&["a"], Some("one"));

        let error = drain_threads(
            &mut held,
            |_| Ok(id_page(&["b"], None)),
            |_| bail!("rate limited"),
            |_| {},
        )
        .unwrap_err();

        assert!(error.to_string().contains("rate limited"), "{error}");
    }

    #[test]
    fn routes_enterprise_hosts_to_their_own_api_mount() {
        let public = parse_repo("owner/repo").unwrap();
        assert_eq!(
            rest_url(&public, "/repos/owner/repo/pulls"),
            "https://api.github.com/repos/owner/repo/pulls"
        );
        assert_eq!(graphql_url(&public), "https://api.github.com/graphql");

        // An explicit github.com is the public API, not an enterprise mount.
        let explicit = parse_repo("github.com/owner/repo").unwrap();
        assert_eq!(graphql_url(&explicit), "https://api.github.com/graphql");

        let enterprise = parse_repo("ghe.corp/owner/repo").unwrap();
        assert_eq!(
            rest_url(&enterprise, "/repos/owner/repo/pulls"),
            "https://ghe.corp/api/v3/repos/owner/repo/pulls"
        );
        assert_eq!(graphql_url(&enterprise), "https://ghe.corp/api/graphql");
        assert_eq!(
            GitHub.pull_request_url(&enterprise, 1),
            "https://ghe.corp/owner/repo/pull/1"
        );
    }

    #[test]
    fn listings_sort_by_update_then_repository_and_number() {
        let pulls = serde_json::json!([
            {"number":9,"title":"Approved","isDraft":false,"reviewDecision":"APPROVED","updatedAt":"2026-09-07T12:00:00Z","additions":10,"deletions":2,"repository":{"nameWithOwner":"a/repo"}},
            {"number":3,"title":"Review","isDraft":false,"reviewDecision":"REVIEW_REQUIRED","updatedAt":"2026-09-08T12:00:00Z","additions":10,"deletions":2,"repository":{"nameWithOwner":"b/repo"}},
            {"number":2,"title":"Draft","isDraft":true,"reviewDecision":null,"updatedAt":"2026-09-08T12:00:00Z","additions":10,"deletions":2,"repository":{"nameWithOwner":"a/repo"}},
            {"number":1,"title":"Changes","isDraft":false,"reviewDecision":"CHANGES_REQUESTED","updatedAt":"2026-09-08T12:00:00Z","additions":10,"deletions":2,"repository":{"nameWithOwner":"b/repo"}}
        ]);
        let local = parse_repository_pull_requests(
            parse_repo("owner/repo").unwrap(),
            &Viewer::default(),
            &serde_json::to_vec(&pulls).unwrap(),
        )
        .unwrap();
        assert_eq!(
            local
                .items
                .iter()
                .map(|item| item.target.number)
                .collect::<Vec<_>>(),
            [1, 2, 3, 9]
        );

        let pages: Vec<_> = pulls.as_array().unwrap().chunks(2).map(|nodes| {
            serde_json::json!({"data":{"viewer":{"pullRequests":{"nodes":nodes}}}})
        }).collect();
        let global =
            parse_user_pull_requests(&serde_json::to_vec(&pages).unwrap())
                .unwrap();
        assert_eq!(
            global
                .items
                .iter()
                .map(|item| item.target.number)
                .collect::<Vec<_>>(),
            [2, 1, 3, 9]
        );
    }

    #[test]
    fn parses_repository_pull_requests_and_moves_the_repository_once() {
        let local = parse_repository_pull_requests(
            parse_repo("owner/repo").unwrap(),
            &Viewer::default(),
            br#"[
                {"number":12,"title":"Draft","author":{"login":"alice"},"isDraft":true,"updatedAt":"2026-09-08T12:00:00Z","additions":10,"deletions":2,"reviewDecision":null},
                {"number":13,"title":"Ready","isDraft":false,"updatedAt":"2026-09-08T12:00:00Z","additions":10,"deletions":2,"reviewDecision":"APPROVED"},
                {"number":14,"title":"Changes","isDraft":false,"updatedAt":"2026-09-08T12:00:00Z","additions":10,"deletions":2,"reviewDecision":"CHANGES_REQUESTED"},
                {"number":15,"title":"Review","isDraft":false,"updatedAt":"2026-09-08T12:00:00Z","additions":10,"deletions":2,"reviewDecision":"REVIEW_REQUIRED"},
                {"number":16,"title":"Unreviewed","isDraft":false,"updatedAt":"2026-09-08T12:00:00Z","additions":10,"deletions":2,"reviewDecision":""}
            ]"#,
        )
        .unwrap();
        assert_eq!(local.scope, PullRequestListScope::Repository);
        assert_eq!(local.items[0].target.number, 12);
        assert_eq!(local.items[0].author, "alice");
        assert!(matches!(local.items[0].review_status, ReviewStatus::Draft));
        assert!(matches!(
            local.items[1].review_status,
            ReviewStatus::Approved
        ));
        assert!(matches!(
            local.items[2].review_status,
            ReviewStatus::ChangesRequested
        ));
        assert!(matches!(
            local.items[3].review_status,
            ReviewStatus::ReviewRequired
        ));
        assert!(matches!(
            local.items[4].review_status,
            ReviewStatus::NoDecision
        ));

        let target = &local.items[1].target;
        assert_eq!(target.repo.slug(), "owner/repo");
        assert_eq!(target.number, 13);
    }

    #[test]
    fn a_summary_counts_the_checks_the_reviewers_and_the_threads() {
        let val: serde_json::Value = serde_json::from_str(
            r#"{"data":{"repository":{"pullRequest":{
                "additions":838,"deletions":55,"changedFiles":4,"isDraft":false,"reviewDecision":"REVIEW_REQUIRED",
                "updatedAt":"2026-08-28T20:04:55Z",
                "author":{"login":"tale"},
                "baseRefName":"main","headRefName":"rows",
                "comments":{"totalCount":2},
                "reviewRequests":{"nodes":[
                    {"requestedReviewer":{"__typename":"User",
                     "login":"dana"}},
                    {"requestedReviewer":{"__typename":"Team",
                     "combinedSlug":"owner/backend"}},
                    {"requestedReviewer":null}
                ]},
                "latestReviews":{"nodes":[
                    {"state":"APPROVED","author":{"login":"alice"}},
                    {"state":"APPROVED","author":{"login":"erin"}},
                    {"state":"CHANGES_REQUESTED","author":{"login":"bob"}},
                    {"state":"DISMISSED","author":{"login":"carol"}}
                ]},
                "reviewThreads":{"totalCount":3,"nodes":[
                    {"isResolved":false},
                    {"isResolved":true},
                    {"isResolved":false}
                ]},
                "commits":{"nodes":[{"commit":{"statusCheckRollup":{
                    "contexts":{"nodes":[
                        {"__typename":"CheckRun","name":"build",
                         "status":"COMPLETED","conclusion":"SUCCESS"},
                        {"__typename":"CheckRun","name":"deploy",
                         "status":"IN_PROGRESS","conclusion":null},
                        {"__typename":"CheckRun","name":"clippy",
                         "status":"COMPLETED","conclusion":"FAILURE"},
                        {"__typename":"CheckRun","name":"docs",
                         "status":"COMPLETED","conclusion":"SKIPPED"},
                        {"__typename":"StatusContext","context":"vercel",
                         "state":"PENDING"}
                    ]}
                }}}]}
            }}}}"#,
        )
        .unwrap();

        let summary = parse_summary(&val).unwrap();

        assert_eq!(summary.review_status, ReviewStatus::ReviewRequired);
        assert_eq!(summary.author, "tale");
        assert_eq!(summary.updated_on, "2026-08-28T20:04:55Z");

        // Failing first, then running, then the rest by name.
        let checks: Vec<(&str, CheckState)> = summary
            .checks
            .iter()
            .map(|check| (check.name.as_str(), check.state))
            .collect();
        assert_eq!(
            checks,
            [
                ("clippy", CheckState::Failed),
                ("deploy", CheckState::Running),
                ("vercel", CheckState::Running),
                ("build", CheckState::Passed),
                ("docs", CheckState::Skipped),
            ]
        );

        // A dismissed review is nobody's verdict, and a team is named as the
        // team it was asked of.
        let reviewers: Vec<(&str, Verdict, bool)> = summary
            .reviewers
            .iter()
            .map(|reviewer| {
                (reviewer.name.as_str(), reviewer.verdict, reviewer.is_team)
            })
            .collect();
        assert_eq!(
            reviewers,
            [
                ("bob", Verdict::ChangesRequested, false),
                ("dana", Verdict::Waiting, false),
                ("owner/backend", Verdict::Waiting, true),
                ("alice", Verdict::Approved, false),
                ("erin", Verdict::Approved, false),
            ]
        );
        assert_eq!(summary.threads.unresolved, 2);
        assert_eq!(summary.threads.total, 3);
        assert!(!summary.threads.is_truncated);
    }

    /// A pull request nothing has run against still has to summarize.
    #[test]
    fn a_summary_survives_an_empty_rollup() {
        let val: serde_json::Value = serde_json::from_str(
            r#"{"data":{"repository":{"pullRequest":{
                "additions":1,"deletions":0,"changedFiles":1,"isDraft":false,"reviewDecision":null,
                "updatedAt":"2026-08-28T20:04:55Z",
                "author":null,
                "baseRefName":"main","headRefName":"rows",
                "comments":{"totalCount":0},
                "reviewRequests":{"nodes":[]},
                "latestReviews":{"nodes":[]},
                "reviewThreads":{"totalCount":0,"nodes":[]},
                "commits":{"nodes":[{"commit":{"statusCheckRollup":null}}]}
            }}}}"#,
        )
        .unwrap();

        let summary = parse_summary(&val).unwrap();

        assert!(summary.checks.is_empty());
        assert!(summary.reviewers.is_empty());
        assert_eq!(summary.author, "");
    }

    #[test]
    fn an_overview_carries_the_description_and_discussion() {
        let value = serde_json::json!({
            "data": { "repository": { "pullRequest": {
                "additions": 1,
                "deletions": 0,
                "changedFiles": 1, "isDraft": false, "reviewDecision": null,
                "updatedAt": "2026-09-03T20:04:55Z",
                "author": { "login": "tale" },
                "baseRefName": "main",
                "headRefName": "overview",
                "body": "Why this exists",
                "comments": { "totalCount": 1 },
                "discussion": { "nodes": [{
                    "id": "IC_1",
                    "fullDatabaseId": "7",
                    "author": { "login": "alice" },
                    "body": "ship it",
                    "createdAt": "2026-09-03T20:04:55Z"
                }] },
                "reviews": { "nodes": [{
                    "id": "PRR_1",
                    "state": "APPROVED",
                    "author": { "login": "bob" },
                    "body": "",
                    "submittedAt": "2026-09-03T21:00:00Z",
                    "comments": { "totalCount": 2 }
                }] },
                "reviewRequests": { "nodes": [] },
                "latestReviews": { "nodes": [] },
                "reviewThreads": { "totalCount": 0, "nodes": [] },
                "commits": { "nodes": [] }
            } } }
        });

        let overview = parse_overview(&value).unwrap();

        assert_eq!(overview.summary.author, "tale");
        assert_eq!(overview.body, "Why this exists");
        assert_eq!(overview.discussion.len(), 1);
        assert_eq!(overview.discussion[0].author, "alice");
        assert_eq!(overview.reviews[0].author, "bob");
        assert_eq!(overview.reviews[0].comments, 2);
    }

    /// More threads than the one page counted makes the tally a floor, which
    /// the panel says out loud rather than reporting a wrong number.
    #[test]
    fn a_thread_page_short_of_the_total_is_marked_truncated() {
        let nodes = (0..100)
            .map(|_| r#"{"isResolved":false}"#)
            .collect::<Vec<_>>()
            .join(",");
        let val: serde_json::Value = serde_json::from_str(&format!(
            r#"{{"data":{{"repository":{{"pullRequest":{{
                "additions":1,"deletions":0,"changedFiles":1,"isDraft":false,"reviewDecision":null,
                "updatedAt":"2026-08-28T20:04:55Z",
                "author":{{"login":"tale"}},
                "baseRefName":"main","headRefName":"rows",
                "comments":{{"totalCount":0}},
                "reviewRequests":{{"nodes":[]}},
                "latestReviews":{{"nodes":[]}},
                "reviewThreads":{{"totalCount":140,"nodes":[{nodes}]}},
                "commits":{{"nodes":[]}}
            }}}}}}}}"#
        ))
        .unwrap();

        let summary = parse_summary(&val).unwrap();

        assert_eq!(summary.threads.unresolved, 100);
        assert_eq!(summary.threads.total, 140);
        assert!(summary.threads.is_truncated);
    }

    #[test]
    fn listing_details_match_ids_without_changing_row_order() {
        let mut rows = vec![
            serde_json::json!({"id":"a", "title":"First"}),
            serde_json::json!({"id":"b", "title":"Second"}),
        ];
        let details = serde_json::json!([
            {"id":"b", "reviewDecision":null, "additions":0, "deletions":0},
            {"id":"a", "reviewDecision":"APPROVED", "additions":4, "deletions":2},
        ]);
        merge_listing_details(&mut rows, &details).unwrap();
        assert_eq!(rows[0]["title"], "First");
        assert_eq!(rows[0]["reviewDecision"], "APPROVED");
        assert_eq!(rows[0]["additions"], 4);
        assert_eq!(rows[1]["title"], "Second");
        assert!(rows[1]["reviewDecision"].is_null());
        assert_eq!(rows[1]["additions"], 0);
    }

    #[test]
    fn incomplete_listing_details_fail_instead_of_inventing_values() {
        for details in [
            serde_json::Value::Null,
            serde_json::json!([null]),
            serde_json::json!([{"id":"other"}]),
            serde_json::json!([{"id":"a", "reviewDecision":null}]),
        ] {
            let mut rows = vec![serde_json::json!({"id":"a"})];
            assert!(merge_listing_details(&mut rows, &details).is_err());
        }
    }

    #[test]
    fn review_requests_rank_the_viewer_over_their_teams() {
        let viewer = Viewer {
            login: "tale".into(),
            teams: HashSet::from([
                "spear-ai/tech-leads".to_owned(),
                "spear-ai/full-stack".to_owned(),
            ]),
        };
        let user = |login: &str| serde_json::json!({"requestedReviewer":{"__typename":"User","login":login}});
        let team = |slug: &str| serde_json::json!({"requestedReviewer":{"__typename":"Team","combinedSlug":slug}});
        let rows = serde_json::json!([
            {"number":1,"updatedAt":"4","reviewRequests":{"nodes":[team("spear-ai/tech-leads"), user("tale")]}},
            {"number":2,"updatedAt":"3","reviewRequests":{"nodes":[team("spear-ai/tech-leads"), team("spear-ai/data"), team("spear-ai/full-stack")]}},
            {"number":3,"updatedAt":"2","reviewRequests":{"nodes":[team("spear-ai/data"), user("alice")]}},
            {"number":4,"updatedAt":"1","reviewRequests":{"nodes":[
                {"requestedReviewer":{"__typename":"Bot","login":"copilot"}}
            ]}}
        ]);
        let rows: Vec<_> = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let mut row = row.clone();
                row["title"] = "Change".into();
                row["isDraft"] = false.into();
                row
            })
            .collect();

        let listing = parse_repository_pull_requests(
            parse_repo("spear-ai/horizon").unwrap(),
            &viewer,
            &serde_json::to_vec(&rows).unwrap(),
        )
        .unwrap();

        assert_eq!(
            listing
                .items
                .iter()
                .map(|item| item.review_request.clone())
                .collect::<Vec<_>>(),
            [
                Some(ReviewRequest::Viewer),
                Some(ReviewRequest::Teams(vec![
                    "full-stack".into(),
                    "tech-leads".into(),
                ])),
                Some(ReviewRequest::Others),
                Some(ReviewRequest::Others),
            ]
        );
    }

    #[test]
    fn lightweight_rows_do_not_invent_review_decisions_or_zero_counts() {
        let listing = parse_repository_pull_requests(
            parse_repo("owner/repo").unwrap(),
            &Viewer::default(),
            br#"[
                {"number":1,"title":"Ready","isDraft":false,"updatedAt":"2026-10-19"},
                {"number":2,"title":"Draft","isDraft":true,"updatedAt":"2026-10-19"}
            ]"#,
        ).unwrap();
        assert!(matches!(
            listing.items[0].review_status,
            ReviewStatus::Loading
        ));
        assert!(matches!(
            listing.items[1].review_status,
            ReviewStatus::Draft
        ));
        assert!(listing.items.iter().all(|item| item.changes.is_none()));
    }

    #[test]
    fn rejects_unknown_review_decisions() {
        let local = parse_repository_pull_requests(
            parse_repo("owner/repo").unwrap(),
            &Viewer::default(),
            br#"[{"number":1,"title":"Unknown","isDraft":false,
                "updatedAt":"2026-09-08T12:00:00Z","additions":10,"deletions":2,"reviewDecision":"QUEUED"}]"#,
        );
        assert!(local.is_err());

        let global = parse_user_pull_requests(
            br#"[{"data":{"viewer":{"pullRequests":{"nodes":[{
                "number":1,"title":"Unknown","isDraft":false,
                "updatedAt":"2026-09-08T12:00:00Z","additions":10,"deletions":2,"reviewDecision":"QUEUED",
                "repository":{"nameWithOwner":"owner/repo"}
            }],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}]"#,
        );
        assert!(global.is_err());
    }
}
