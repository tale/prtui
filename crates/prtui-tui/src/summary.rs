//! The lines the summary panel shows about one pull request.
//!
//! It answers whether a review is worth opening: who it is waiting on, what is
//! failing, and how much is left unresolved. The reviewers are named, since
//! that is usually the reason a pull request is on the list at all. The checks
//! are folded away until asked for: a busy repository reports dozens, and the
//! tally is what a reader wants first.

use crate::renderer::Theme;
use prtui_core::{
    Check, CheckState, ReviewStatus, Reviewer, Summary, Threads, Verdict,
};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Columns the labels are padded to, so the values line up under each other.
const LABEL_WIDTH: usize = 17;

/// Columns a named reviewer is padded to before their verdict.
const NAME_WIDTH: usize = 28;

/// The row the checks fold sits on, which is the row `<CR>` opens it from.
pub const fn checks_row(summary: &Summary) -> usize {
    // The head, the blank under it, the reviewers and their blank.
    4 + summary.reviewers.len()
}

pub fn build(
    summary: &Summary,
    is_checks_open: bool,
    theme: Theme,
) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                format!("@{}", summary.author),
                Style::default()
                    .fg(theme.heading)
                    .add_modifier(Modifier::BOLD),
            ),
            dim("  ", theme),
            Span::styled(
                format!("{} → {}", summary.head_ref, summary.base_ref),
                Style::default().fg(theme.muted),
            ),
        ]),
        Line::default(),
        row("  ", "reviewers", reviewer_tally(summary, theme), theme),
    ];

    lines.extend(
        summary
            .reviewers
            .iter()
            .map(|reviewer| reviewer_row(reviewer, theme)),
    );

    lines.push(Line::default());
    lines.push(row(
        if is_checks_open { "▾ " } else { "▸ " },
        "checks",
        check_tally(summary, theme),
        theme,
    ));

    if is_checks_open {
        lines
            .extend(summary.checks.iter().map(|check| check_row(check, theme)));
    }

    lines.extend([
        Line::default(),
        row("  ", "threads", threads(&summary.threads, theme), theme),
        row(
            "  ",
            "comments",
            vec![Span::styled(
                summary.comments.to_string(),
                Style::default().fg(theme.code),
            )],
            theme,
        ),
        row("  ", "changes", changes(summary, theme), theme),
        row(
            "  ",
            "updated (local)",
            vec![Span::styled(
                crate::datetime::format_local(&summary.updated_on),
                Style::default().fg(theme.muted),
            )],
            theme,
        ),
    ]);

    lines
}

/// The same facts stacked for a narrow column beside the conversation. Only
/// the checks that still need attention are named: the tally covers the rest.
pub fn sidebar(
    summary: &Summary,
    width: usize,
    theme: Theme,
) -> Vec<Line<'static>> {
    let heading = |text: &'static str| {
        Line::styled(
            text,
            Style::default()
                .fg(theme.muted)
                .add_modifier(Modifier::BOLD),
        )
    };
    let code = Style::default().fg(theme.code);

    let mut lines = vec![heading("Reviewers")];
    lines.extend(review_standing(summary, theme));
    if summary.reviewers.is_empty() {
        lines.push(Line::from(dim("no reviews requested", theme)));
    }
    for reviewer in &summary.reviewers {
        let glyph = Span::styled(
            format!("{} ", verdict_glyph(reviewer.verdict)),
            Style::default().fg(verdict_color(reviewer.verdict, theme)),
        );
        lines.extend(wrapped(
            glyph,
            &format!("@{}", reviewer.name),
            code,
            width,
        ));
    }

    if !summary.code_owners.is_empty() {
        lines.extend([Line::default(), heading("Code owners")]);
    }
    for owner in &summary.code_owners {
        // An email address names nobody GitHub can mention.
        let name = if owner.contains('@') {
            owner.clone()
        } else {
            format!("@{owner}")
        };
        lines.extend(wrapped(Span::raw(""), &name, code, width));
    }

    lines.extend([Line::default(), heading("Checks")]);
    if summary.checks.is_empty() {
        lines.push(Line::from(dim("no checks", theme)));
    } else {
        let mut tally = Vec::new();
        for state in [
            CheckState::Failed,
            CheckState::Running,
            CheckState::Passed,
            CheckState::Skipped,
        ] {
            let count = summary
                .checks
                .iter()
                .filter(|check| check.state == state)
                .count();
            if count == 0 {
                continue;
            }
            if !tally.is_empty() {
                tally.push(Span::raw("  "));
            }
            tally.push(Span::styled(
                format!("{} {count}", check_glyph(state)),
                Style::default().fg(check_color(state, theme)),
            ));
        }
        lines.push(Line::from(tally));
    }
    for check in summary.checks.iter().filter(|check| {
        matches!(check.state, CheckState::Failed | CheckState::Running)
    }) {
        let glyph = Span::styled(
            format!("{} ", check_glyph(check.state)),
            Style::default().fg(check_color(check.state, theme)),
        );
        lines.extend(wrapped(glyph, &check.name, code, width));
    }

    lines.extend([
        Line::default(),
        heading("Threads"),
        Line::from(threads(&summary.threads, theme)),
        Line::default(),
        heading("Changes"),
        Line::from(changes(summary, theme)),
        Line::default(),
        heading("Branches"),
    ]);
    lines.extend(wrapped(Span::raw(""), &summary.head_ref, code, width));
    let arrow = Span::styled("→ ", Style::default().fg(theme.muted));
    let muted = Style::default().fg(theme.muted);
    lines.extend(wrapped(arrow, &summary.base_ref, muted, width));

    let updated = crate::datetime::format_local(&summary.updated_on);
    if !updated.is_empty() {
        lines.extend([
            Line::default(),
            heading("Updated"),
            Line::styled(updated, muted),
        ]);
    }

    lines
}

// `text` after `lead`, carried onto as many rows as it takes, each one
// starting under the text. A row ends after a `/` or `-` when one falls in
// its second half, so a team name breaks between its words.
fn wrapped(
    lead: Span<'static>,
    text: &str,
    style: Style,
    width: usize,
) -> Vec<Line<'static>> {
    let indent = lead.width();
    let budget = width.saturating_sub(indent).max(1);
    let chars: Vec<char> = text.chars().collect();

    let mut lines = Vec::new();
    let mut lead = Some(lead);
    let mut rest = chars.as_slice();
    while !rest.is_empty() {
        let end = if rest.len() <= budget {
            rest.len()
        } else {
            rest[..budget]
                .iter()
                .rposition(|&c| c == '/' || c == '-')
                .map(|at| at + 1)
                .filter(|&end| end > budget / 2)
                .unwrap_or(budget)
        };

        let head = lead.take().unwrap_or_else(|| Span::raw(" ".repeat(indent)));
        let piece: String = rest[..end].iter().collect();
        lines.push(Line::from(vec![head, Span::styled(piece, style)]));
        rest = &rest[end..];
    }

    lines
}

// How far the review is from what the base branch asks. A draft says nothing:
// the header already calls it one.
fn review_standing(summary: &Summary, theme: Theme) -> Option<Line<'static>> {
    let approvals = summary
        .reviewers
        .iter()
        .filter(|reviewer| reviewer.verdict == Verdict::Approved)
        .count();
    let (text, color) =
        match (&summary.review_status, summary.required_approvals) {
            (ReviewStatus::Approved, _) => {
                ("approved".to_owned(), theme.success)
            }
            (ReviewStatus::ChangesRequested, _) => {
                ("changes requested".to_owned(), theme.danger)
            }
            (ReviewStatus::ReviewRequired, Some(required)) => (
                format!("{approvals} of {required} approvals"),
                theme.warning,
            ),
            (ReviewStatus::ReviewRequired, None) => {
                ("approval required".to_owned(), theme.warning)
            }
            (
                ReviewStatus::Draft
                | ReviewStatus::Loading
                | ReviewStatus::NoDecision,
                _,
            ) => return None,
        };

    Some(Line::styled(text, Style::default().fg(color)))
}

/// A labelled row, under the two-column gutter the fold marker sits in.
fn row(
    marker: &str,
    label: &str,
    values: Vec<Span<'static>>,
    theme: Theme,
) -> Line<'static> {
    let mut spans = vec![
        Span::styled(
            marker.to_owned(),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{label:LABEL_WIDTH$}"),
            Style::default().fg(theme.dim),
        ),
    ];
    spans.extend(values);

    Line::from(spans)
}

fn reviewer_row(reviewer: &Reviewer, theme: Theme) -> Line<'static> {
    let color = verdict_color(reviewer.verdict, theme);
    let name = if reviewer.is_team {
        format!("@{} (team)", reviewer.name)
    } else {
        format!("@{}", reviewer.name)
    };

    Line::from(vec![
        Span::styled(
            format!("    {} ", verdict_glyph(reviewer.verdict)),
            Style::default().fg(color),
        ),
        Span::styled(
            format!("{name:NAME_WIDTH$}"),
            Style::default().fg(theme.code),
        ),
        Span::styled(
            reviewer.verdict.label().to_owned(),
            Style::default().fg(color),
        ),
    ])
}

fn check_row(check: &Check, theme: Theme) -> Line<'static> {
    let color = check_color(check.state, theme);

    Line::from(vec![
        Span::styled(
            format!("    {} ", check_glyph(check.state)),
            Style::default().fg(color),
        ),
        Span::styled(check.name.clone(), Style::default().fg(theme.code)),
    ])
}

fn reviewer_tally(summary: &Summary, theme: Theme) -> Vec<Span<'static>> {
    if summary.reviewers.is_empty() {
        return vec![dim("no reviews requested", theme)];
    }

    let mut parts = Vec::with_capacity(7);
    for verdict in [
        Verdict::ChangesRequested,
        Verdict::Waiting,
        Verdict::Commented,
        Verdict::Approved,
    ] {
        let tally = summary
            .reviewers
            .iter()
            .filter(|reviewer| reviewer.verdict == verdict)
            .count();

        push(
            &mut parts,
            tally,
            verdict.label(),
            verdict_color(verdict, theme),
            theme,
        );
    }

    parts
}

fn check_tally(summary: &Summary, theme: Theme) -> Vec<Span<'static>> {
    if summary.checks.is_empty() {
        return vec![dim("no checks", theme)];
    }

    let mut parts = Vec::with_capacity(7);
    for (state, label) in [
        (CheckState::Failed, "failed"),
        (CheckState::Running, "running"),
        (CheckState::Passed, "passed"),
        (CheckState::Skipped, "skipped"),
    ] {
        let tally = summary
            .checks
            .iter()
            .filter(|check| check.state == state)
            .count();

        push(&mut parts, tally, label, check_color(state, theme), theme);
    }

    parts
}

fn threads(threads: &Threads, theme: Theme) -> Vec<Span<'static>> {
    if threads.total == 0 {
        return vec![dim("no threads", theme)];
    }

    let color = if threads.unresolved == 0 {
        theme.success
    } else {
        theme.purple
    };
    // A truncated page counted a floor rather than the whole tally.
    let unresolved = if threads.is_truncated {
        format!("{}+", threads.unresolved)
    } else {
        threads.unresolved.to_string()
    };

    vec![
        Span::styled(unresolved, Style::default().fg(color)),
        dim(" unresolved of ", theme),
        Span::styled(
            threads.total.to_string(),
            Style::default().fg(theme.muted),
        ),
    ]
}

fn changes(summary: &Summary, theme: Theme) -> Vec<Span<'static>> {
    vec![
        Span::styled(
            format!("{} files", summary.changed_files),
            Style::default().fg(theme.code),
        ),
        dim(" · ", theme),
        Span::styled(
            format!("+{}", summary.additions),
            Style::default().fg(theme.success),
        ),
        dim(" ", theme),
        Span::styled(
            format!("−{}", summary.deletions),
            Style::default().fg(theme.danger),
        ),
    ]
}

pub(crate) const fn verdict_color(verdict: Verdict, theme: Theme) -> Color {
    match verdict {
        Verdict::Approved => theme.success,
        Verdict::ChangesRequested => theme.danger,
        Verdict::Waiting => theme.warning,
        Verdict::Commented => theme.muted,
    }
}

pub(crate) const fn verdict_glyph(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Approved => "✓",
        Verdict::ChangesRequested => "✗",
        Verdict::Waiting => "◦",
        Verdict::Commented => "·",
    }
}

const fn check_color(state: CheckState, theme: Theme) -> Color {
    match state {
        CheckState::Passed => theme.success,
        CheckState::Failed => theme.danger,
        CheckState::Running => theme.warning,
        CheckState::Skipped => theme.muted,
    }
}

const fn check_glyph(state: CheckState) -> &'static str {
    match state {
        CheckState::Passed => "✓",
        CheckState::Failed => "✗",
        CheckState::Running => "●",
        CheckState::Skipped => "⊘",
    }
}

fn push(
    parts: &mut Vec<Span<'static>>,
    tally: usize,
    label: &str,
    color: Color,
    theme: Theme,
) {
    if tally == 0 {
        return;
    }

    if !parts.is_empty() {
        parts.push(dim(" · ", theme));
    }

    parts.push(Span::styled(
        format!("{tally} {label}"),
        Style::default().fg(color),
    ));
}

fn dim(text: &'static str, theme: Theme) -> Span<'static> {
    Span::styled(text, Style::default().fg(theme.dim))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str, state: CheckState) -> Check {
        Check {
            name: name.into(),
            state,
        }
    }

    fn reviewer(name: &str, verdict: Verdict) -> Reviewer {
        Reviewer {
            name: name.into(),
            is_team: false,
            verdict,
        }
    }

    fn summary() -> Summary {
        Summary {
            review_status: prtui_core::ReviewStatus::NoDecision,
            required_approvals: None,
            code_owners: Vec::new(),
            author: "tale".into(),
            base_ref: "main".into(),
            head_ref: "rows".into(),
            additions: 120,
            deletions: 34,
            changed_files: 7,
            updated_on: "2026-08-20".into(),
            comments: 3,
            checks: vec![
                check("clippy", CheckState::Failed),
                check("deploy", CheckState::Running),
                check("build", CheckState::Passed),
            ],
            reviewers: vec![
                reviewer("bob", Verdict::ChangesRequested),
                Reviewer {
                    name: "owner/backend".into(),
                    is_team: true,
                    verdict: Verdict::Waiting,
                },
                reviewer("alice", Verdict::Approved),
            ],
            threads: Threads {
                unresolved: 4,
                total: 11,
                is_truncated: false,
            },
        }
    }

    fn text(summary: &Summary, is_checks_open: bool) -> Vec<String> {
        build(summary, is_checks_open, Theme::dark())
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// Who a pull request is waiting on is the reason it is on the list, so
    /// the reviewers are named rather than counted.
    #[test]
    fn every_reviewer_is_named_with_where_they_stand() {
        let lines = text(&summary(), false);

        assert!(lines.iter().any(|line| {
            line.contains("1 changes requested · 1 waiting · 1 approved")
        }));
        assert!(lines.iter().any(|line| {
            line.contains("@bob") && line.contains("changes requested")
        }));
        assert!(
            lines.iter().any(
                |line| line.contains("@alice") && line.contains("approved")
            )
        );
    }

    #[test]
    fn the_sidebar_says_what_the_branch_still_needs_and_from_whom() {
        let sidebar = |summary: &Summary| -> Vec<String> {
            sidebar(summary, 24, Theme::dark())
                .iter()
                .map(ToString::to_string)
                .collect()
        };

        let mut needed = summary();
        needed.review_status = ReviewStatus::ReviewRequired;
        needed.required_approvals = Some(2);
        needed.code_owners = vec![
            "spear-ai/platform-infrastructure-reviewers".into(),
            "x@y.dev".into(),
        ];
        let lines = sidebar(&needed);

        assert_eq!(lines[..2], ["Reviewers", "1 of 2 approvals"]);

        // A long team name carries on under itself rather than being cut.
        let owners =
            lines.iter().position(|line| line == "Code owners").unwrap();
        assert_eq!(
            lines[owners + 1..owners + 4],
            ["@spear-ai/platform-", "infrastructure-reviewers", "x@y.dev"]
        );

        let mut nobody = summary();
        nobody.review_status = ReviewStatus::Draft;
        nobody.reviewers.clear();
        assert_eq!(
            sidebar(&nobody)[..2],
            ["Reviewers", "no reviews requested"]
        );
    }

    #[test]
    fn the_fold_row_is_where_the_checks_are_written() {
        let summary = summary();
        let lines = text(&summary, false);

        assert!(lines[checks_row(&summary)].contains("checks"));
    }

    #[test]
    fn the_checks_are_a_tally_until_the_fold_is_opened() {
        let folded = text(&summary(), false);

        assert!(folded.iter().any(|line| {
            line.contains('▸')
                && line.contains("1 failed · 1 running · 1 passed")
        }));
        assert!(!folded.iter().any(|line| line.contains("clippy")));

        let opened = text(&summary(), true);

        assert!(opened.iter().any(|line| line.contains('▾')));
        assert!(opened.iter().any(|line| line.contains("clippy")));
        assert!(opened.iter().any(|line| line.contains("deploy")));
    }

    /// A count of zero says nothing, so a clean pull request reads as clean
    /// rather than as a row of zeroes.
    #[test]
    fn empty_tallies_are_left_out() {
        let mut summary = summary();
        summary.checks = Vec::new();
        summary.reviewers = Vec::new();
        summary.threads = Threads {
            unresolved: 0,
            total: 0,
            is_truncated: false,
        };
        let lines = text(&summary, true);

        assert!(lines.iter().any(|line| line.contains("no checks")));
        assert!(
            lines
                .iter()
                .any(|line| line.contains("no reviews requested"))
        );
        assert!(lines.iter().any(|line| line.contains("no threads")));
    }

    /// More threads than the page counted makes the tally a floor.
    #[test]
    fn a_truncated_thread_page_says_so() {
        let mut summary = summary();
        summary.threads = Threads {
            unresolved: 100,
            total: 140,
            is_truncated: true,
        };

        assert!(
            text(&summary, false)
                .iter()
                .any(|line| line.contains("100+ unresolved of 140"))
        );
    }
}
