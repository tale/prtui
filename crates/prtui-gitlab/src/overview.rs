use anyhow::{Context, Result, bail};
use prtui_core::{
    Comment, PullRequestOverview, Repo, Review, ReviewStatus, Summary, Threads,
    Verdict,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::ids::{CommentRef, ReplyRef};
use crate::wire::{
    WireApproval, WireApprovals, WireJob, WireReviewer, WireUser,
};
use crate::{host_of, transport, wire};

const PAGE_SIZE: u32 = 50;
const MR_PATH: &str = "/data/project/mergeRequest";
const PAGE_INFO: &str = "pageInfo { hasNextPage endCursor }";
const REVIEWERS: &str =
    "nodes { username name mergeRequestInteraction { reviewState } }";
const APPROVALS: &str = "nodes { username name }";
const JOBS: &str = "nodes { name status }";
const NOTES: &str = r"
  nodes {
    id body createdAt system resolved
    author { username name }
    position { positionType }
    discussion { id }
  }
";

// Approval rules only exist in GitLab's enterprise edition. The community
// edition has none of these fields and refuses any query that names them.
const APPROVALS_QUERY: &str = r"
query($path: ID!, $iid: String!) {
  project(fullPath: $path) {
    mergeRequest(iid: $iid) {
      approvalsRequired approvalsLeft
      approvalState {
        rules {
          type
          groups { nodes { fullPath } }
          users { nodes { username } }
        }
      }
    }
  }
}";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergeApprovals {
    approvals_required: Option<u32>,
    approvals_left: Option<u32>,
    approval_state: Option<ApprovalState>,
}

#[derive(Deserialize)]
struct ApprovalState {
    rules: Vec<ApprovalRule>,
}

#[derive(Deserialize)]
struct ApprovalRule {
    #[serde(rename = "type")]
    kind: Option<String>,
    groups: Option<Nodes<Group>>,
    users: Option<Nodes<Username>>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Group {
    full_path: String,
}

#[derive(Deserialize)]
struct Username {
    username: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connection<T> {
    nodes: Vec<T>,
    page_info: PageInfo,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergeRequest {
    draft: bool,
    author: Option<WireUser>,
    description: Option<String>,
    source_branch: String,
    target_branch: String,
    updated_at: String,
    diff_stats_summary: Option<DiffStats>,
    reviewers: Connection<Reviewer>,
    approved_by: Connection<WireUser>,
    pipelines: Pipelines,
    notes: Connection<Note>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiffStats {
    additions: u32,
    deletions: u32,
    file_count: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reviewer {
    #[serde(flatten)]
    user: WireUser,
    merge_request_interaction: Option<Interaction>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Interaction {
    review_state: Option<String>,
}

#[derive(Deserialize)]
struct Pipelines {
    nodes: Vec<Pipeline>,
}

#[derive(Deserialize)]
struct Pipeline {
    id: String,
    project: Project,
    jobs: Connection<WireJob>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Project {
    full_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Note {
    id: String,
    body: String,
    created_at: String,
    author: Option<WireUser>,
    system: bool,
    resolved: bool,
    position: Option<Value>,
    discussion: Discussion,
}

#[derive(Deserialize)]
struct Discussion {
    id: String,
}

fn query(selection: &str) -> String {
    format!(
        r"
query($path: ID!, $iid: String!, $first: Int!, $after: String) {{
  project(fullPath: $path) {{
    mergeRequest(iid: $iid) {{ {selection} }}
  }}
}}"
    )
}

fn connection(field: &str, args: &str, selection: &str) -> String {
    format!(
        "{field}(first: $first, after: $after{args}) {{ {selection} {PAGE_INFO} }}"
    )
}

fn overview_query() -> String {
    query(&format!(
        r"
      draft description sourceBranch targetBranch updatedAt
      author {{ username name }}
      diffStatsSummary {{ additions deletions fileCount }}
      {}
      {}
      pipelines(first: 1) {{ nodes {{ id project {{ fullPath }} {} }} }}
      {}
    ",
        connection("reviewers", "", REVIEWERS),
        connection("approvedBy", "", APPROVALS),
        connection("jobs", ", retried: false, jobKind: BUILD", JOBS),
        connection("notes", ", filter: ONLY_COMMENTS", NOTES),
    ))
}

pub async fn fetch(repo: &Repo, number: u32) -> Result<PullRequestOverview> {
    let token = transport::token(host_of(repo)).await;
    let url = format!("https://{}/api/graphql", host_of(repo));
    let variables = json!({
        "path": format!("{}/{}", repo.namespace, repo.name),
        "iid": number.to_string(), "first": PAGE_SIZE, "after": null,
    });

    tokio::task::spawn_blocking(move || {
        read(&url, token.as_deref(), variables, number)
    })
    .await
    .context("request task failed")?
}

fn read(
    url: &str,
    token: Option<&str>,
    variables: Value,
    number: u32,
) -> Result<PullRequestOverview> {
    let mr: MergeRequest =
        request(url, token, &overview_query(), &variables, MR_PATH)?;
    let approval_variables =
        json!({ "path": variables["path"], "iid": variables["iid"] });
    let stats = mr
        .diff_stats_summary
        .context("GitLab is still preparing this merge request's diff")?;
    let reviewers = complete(
        url,
        token,
        mr.reviewers,
        &query(&connection("reviewers", "", REVIEWERS)),
        variables.clone(),
        &format!("{MR_PATH}/reviewers"),
    )?;
    let approvals = complete(
        url,
        token,
        mr.approved_by,
        &query(&connection("approvedBy", "", APPROVALS)),
        variables.clone(),
        &format!("{MR_PATH}/approvedBy"),
    )?;
    let notes = complete(
        url,
        token,
        mr.notes,
        &query(&connection("notes", ", filter: ONLY_COMMENTS", NOTES)),
        variables,
        &format!("{MR_PATH}/notes"),
    )?;
    let checks = if let Some(pipeline) = mr.pipelines.nodes.into_iter().next() {
        let query = format!(
            r"
query($path: ID!, $id: CiPipelineID!, $first: Int!, $after: String) {{
  project(fullPath: $path) {{ pipeline(id: $id) {{ {} }} }}
}}",
            connection("jobs", ", retried: false, jobKind: BUILD", JOBS)
        );
        let variables = json!({ "path": pipeline.project.full_path, "id": pipeline.id, "first": PAGE_SIZE });
        let jobs = complete(
            url,
            token,
            pipeline.jobs,
            &query,
            variables,
            "/data/project/pipeline/jobs",
        )?;
        jobs.into_iter()
            .map(|mut job| {
                job.status.make_ascii_lowercase();
                job.into_check()
            })
            .collect()
    } else {
        Vec::new()
    };

    let requested: Vec<_> = reviewers
        .into_iter()
        .map(|reviewer| WireReviewer {
            user: reviewer.user,
            state: reviewer
                .merge_request_interaction
                .and_then(|interaction| interaction.review_state)
                .unwrap_or_default()
                .to_ascii_lowercase(),
        })
        .collect();
    let approved = WireApprovals {
        approved_by: approvals
            .into_iter()
            .map(|user| WireApproval { user })
            .collect(),
    };
    let reviews = reviews(&notes);
    let (discussion, threads) = discussion(notes, number)?;

    // Without the enterprise edition there are no rules to report.
    let approvals: Option<MergeApprovals> =
        request(url, token, APPROVALS_QUERY, &approval_variables, MR_PATH).ok();
    let reviewers = wire::reviewers(&requested, &approved);
    let required_approvals = approvals
        .as_ref()
        .and_then(|approvals| approvals.approvals_required)
        .filter(|&count| count > 0);

    Ok(PullRequestOverview {
        summary: Summary {
            review_status: review_status(
                mr.draft,
                &reviewers,
                approvals.as_ref(),
            ),
            required_approvals,
            code_owners: approvals
                .as_ref()
                .map(code_owners)
                .unwrap_or_default(),
            author: mr
                .author
                .as_ref()
                .map(WireUser::display)
                .unwrap_or_default(),
            base_ref: mr.target_branch,
            head_ref: mr.source_branch,
            additions: stats.additions,
            deletions: stats.deletions,
            changed_files: stats.file_count,
            updated_on: mr.updated_at,
            comments: discussion.len() as u32,
            checks,
            reviewers,
            threads,
        },
        body: mr.description.unwrap_or_default(),
        discussion,
        reviews,
    })
}

// GitLab blocks a merge on a requested change, then on approvals still owed.
// With no approvals required they are optional and nothing is decided.
fn review_status(
    is_draft: bool,
    reviewers: &[prtui_core::Reviewer],
    approvals: Option<&MergeApprovals>,
) -> ReviewStatus {
    if is_draft {
        return ReviewStatus::Draft;
    }
    if reviewers
        .iter()
        .any(|reviewer| reviewer.verdict == Verdict::ChangesRequested)
    {
        return ReviewStatus::ChangesRequested;
    }

    let Some(approvals) = approvals else {
        return ReviewStatus::NoDecision;
    };
    match (approvals.approvals_required, approvals.approvals_left) {
        (Some(required), Some(0)) if required > 0 => ReviewStatus::Approved,
        (Some(required), _) if required > 0 => ReviewStatus::ReviewRequired,
        _ => ReviewStatus::NoDecision,
    }
}

// The groups and users the code owner rules name, each once.
fn code_owners(approvals: &MergeApprovals) -> Vec<String> {
    let rules = approvals
        .approval_state
        .iter()
        .flat_map(|state| &state.rules)
        .filter(|rule| rule.kind.as_deref() == Some("CODE_OWNER"));

    let mut owners: Vec<String> = Vec::new();
    for rule in rules {
        let groups = rule
            .groups
            .iter()
            .flat_map(|groups| &groups.nodes)
            .map(|group| &group.full_path);
        let users = rule
            .users
            .iter()
            .flat_map(|users| &users.nodes)
            .map(|user| &user.username);

        for owner in groups.chain(users) {
            if !owners.contains(owner) {
                owners.push(owner.clone());
            }
        }
    }

    owners
}

fn request<T: DeserializeOwned>(
    url: &str,
    token: Option<&str>,
    query: &str,
    variables: &Value,
    path: &str,
) -> Result<T> {
    let mut response = transport::graphql(url, token, query, variables)?;
    let value = response.pointer_mut(path).filter(|value| !value.is_null())
        .context("GitLab overview is unavailable; check the project and authentication")?;
    serde_json::from_value(value.take())
        .context("failed to parse GitLab overview")
}

fn complete<T: DeserializeOwned>(
    url: &str,
    token: Option<&str>,
    mut page: Connection<T>,
    query: &str,
    mut variables: Value,
    path: &str,
) -> Result<Vec<T>> {
    let mut items = Vec::new();
    let mut cursors = HashSet::new();
    loop {
        items.extend(page.nodes);
        if !page.page_info.has_next_page {
            return Ok(items);
        }

        let cursor = page
            .page_info
            .end_cursor
            .filter(|cursor| !cursor.is_empty())
            .context("GitLab pagination is missing its next cursor")?;
        if !cursors.insert(cursor.clone()) {
            bail!("GitLab pagination did not advance");
        }
        variables["after"] = json!(cursor);
        page = request(url, token, query, &variables, path)?;
    }
}

fn local_id(id: &str) -> Result<&str> {
    id.strip_prefix("gid://gitlab/")
        .and_then(|id| id.split_once('/'))
        .map(|(_, id)| id)
        .filter(|id| !id.is_empty() && !id.contains('/'))
        .context("invalid GitLab GraphQL ID")
}

fn reviews(notes: &[Note]) -> Vec<Review> {
    let mut reviews: Vec<Review> = notes
        .iter()
        .filter(|note| note.system)
        .filter_map(|note| {
            Some(Review {
                id: note.id.as_str().into(),
                author: note
                    .author
                    .as_ref()
                    .map(WireUser::display)
                    .unwrap_or_default(),
                verdict: wire::system_verdict(&note.body)?,
                body: String::new(),
                submitted_at: note.created_at.clone(),
                comments: 0,
                // A GraphQL id ends in the number a note's anchor uses.
                link_target: note
                    .id
                    .rsplit_once('/')
                    .map(|(_, number)| number.into()),
            })
        })
        .collect();

    reviews.sort_by(|a, b| a.submitted_at.cmp(&b.submitted_at));
    reviews
}

fn discussion(
    notes: Vec<Note>,
    number: u32,
) -> Result<(Vec<Comment>, Threads)> {
    let mut groups: Vec<Vec<Note>> = Vec::new();
    let mut indices = HashMap::new();
    for note in notes.into_iter().filter(|note| !note.system) {
        let index =
            *indices
                .entry(note.discussion.id.clone())
                .or_insert_with(|| {
                    groups.push(Vec::new());
                    groups.len() - 1
                });
        groups[index].push(note);
    }

    let mut comments = Vec::new();
    let mut threads = Threads {
        unresolved: 0,
        total: 0,
        is_truncated: false,
    };
    for notes in groups {
        let first = &notes[0];
        if first.position.is_some() {
            threads.total += 1;
            threads.unresolved += u32::from(!first.resolved);
            continue;
        }

        for note in notes {
            let id = local_id(&note.id)?
                .parse()
                .context("invalid GitLab note ID")?;
            let discussion = local_id(&note.discussion.id)?.to_owned();
            comments.push(Comment {
                id: Arc::from(
                    CommentRef::Published {
                        mr: number,
                        note: id,
                    }
                    .to_string(),
                ),
                reply_target: Some(Arc::from(
                    ReplyRef {
                        discussion,
                        note: id,
                    }
                    .to_string(),
                )),
                author: note
                    .author
                    .as_ref()
                    .map(WireUser::display)
                    .unwrap_or_default(),
                body: note.body,
                created_at: note.created_at,
                is_pending: false,
                review: None,
            });
        }
    }

    Ok((comments, threads))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: u32, discussion: &str, is_inline: bool) -> Note {
        serde_json::from_value(json!({
            "id": format!("gid://gitlab/Note/{id}"),
            "body": format!("Note {id}"),
            "createdAt": "2026-09-16T00:00:00Z",
            "system": false, "resolved": false,
            "position": is_inline.then(|| json!({"positionType":"text"})),
            "author": {"username":"alice", "name":"Alice"},
            "discussion": {"id":format!("gid://gitlab/Discussion/{discussion}")}
        }))
        .unwrap()
    }

    fn approvals(required: u32, left: u32) -> MergeApprovals {
        serde_json::from_value(json!({
            "approvalsRequired": required,
            "approvalsLeft": left,
            "approvalState": {"rules": [
                {"type": "REGULAR", "groups": {"nodes": [{"fullPath": "org/leads"}]},
                 "users": {"nodes": []}},
                {"type": "CODE_OWNER", "groups": {"nodes": [{"fullPath": "org/platform/infra"}]},
                 "users": {"nodes": [{"username": "alice"}]}},
                {"type": "CODE_OWNER", "groups": {"nodes": [{"fullPath": "org/platform/infra"}]},
                 "users": {"nodes": []}}
            ]}
        }))
        .unwrap()
    }

    fn reviewer(verdict: Verdict) -> prtui_core::Reviewer {
        prtui_core::Reviewer {
            name: "bob".into(),
            is_team: false,
            verdict,
        }
    }

    #[test]
    fn code_owners_come_from_the_code_owner_rules_only() {
        assert_eq!(
            code_owners(&approvals(2, 1)),
            ["org/platform/infra", "alice"]
        );
    }

    #[test]
    fn the_review_stands_where_the_approval_rules_put_it() {
        let waiting = [reviewer(Verdict::Waiting)];
        let blocked = [reviewer(Verdict::ChangesRequested)];

        assert_eq!(
            review_status(true, &blocked, Some(&approvals(2, 2))),
            ReviewStatus::Draft
        );
        assert_eq!(
            review_status(false, &blocked, Some(&approvals(2, 0))),
            ReviewStatus::ChangesRequested
        );
        assert_eq!(
            review_status(false, &waiting, Some(&approvals(2, 1))),
            ReviewStatus::ReviewRequired
        );
        assert_eq!(
            review_status(false, &waiting, Some(&approvals(2, 0))),
            ReviewStatus::Approved
        );

        // Optional approvals, and the community edition's missing rules,
        // decide nothing.
        assert_eq!(
            review_status(false, &waiting, Some(&approvals(0, 0))),
            ReviewStatus::NoDecision
        );
        assert_eq!(
            review_status(false, &waiting, None),
            ReviewStatus::NoDecision
        );
    }

    #[test]
    fn discussion_separates_threads_and_preserves_reply_targets() {
        let mut resolved = note(3, "resolved", true);
        resolved.resolved = true;
        let notes = vec![
            note(1, "general", false),
            note(2, "inline", true),
            resolved,
            note(4, "general", false),
            note(5, "inline", false),
        ];
        let (comments, threads) = discussion(notes, 42).unwrap();
        assert_eq!(threads.total, 2);
        assert_eq!(threads.unresolved, 1);
        assert!(!threads.is_truncated);
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0].id.as_ref(), "42:n1");
        assert_eq!(comments[1].reply_target.as_deref(), Some("general:4"));
        assert_eq!(comments[0].author, "Alice");
        assert_eq!(comments[0].body, "Note 1");
    }

    #[test]
    fn discussion_omits_system_notes_and_handles_missing_authors() {
        let mut system = note(1, "system", false);
        system.system = true;
        let mut deleted_author = note(2, "general", false);
        deleted_author.author = None;
        let (comments, threads) =
            discussion(vec![system, deleted_author], 42).unwrap();
        assert_eq!(threads.total, 0);
        assert_eq!(comments.len(), 1);
        assert!(comments[0].author.is_empty());
    }

    #[test]
    fn verdict_system_notes_become_reviews() {
        let mut approved = note(1, "a", false);
        approved.system = true;
        approved.body = "approved this merge request".into();
        approved.created_at = "2026-09-17T00:00:00Z".into();
        let mut requested = note(2, "b", false);
        requested.system = true;
        requested.body = "requested changes".into();
        let mut assigned = note(3, "c", false);
        assigned.system = true;
        assigned.body = "assigned to @alice".into();

        let reviews =
            reviews(&[approved, requested, assigned, note(4, "d", false)]);
        let verdicts: Vec<_> =
            reviews.iter().map(|review| review.verdict).collect();

        assert_eq!(
            verdicts,
            [
                prtui_core::Verdict::ChangesRequested,
                prtui_core::Verdict::Approved
            ]
        );
        assert_eq!(reviews[0].author, "Alice");
    }

    #[test]
    fn malformed_graphql_ids_are_rejected() {
        for id in [
            "123",
            "gid://github/Note/1",
            "gid://gitlab/Note/",
            "gid://gitlab/Note/a/b",
        ] {
            assert!(local_id(id).is_err());
        }
    }
}
